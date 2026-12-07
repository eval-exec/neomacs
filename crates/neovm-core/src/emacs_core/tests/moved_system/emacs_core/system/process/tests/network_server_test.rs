//! Issue #944's TCP server and server.el regression paths on every OS.

#[cfg(target_os = "linux")]
#[test]
fn network_socket_option_os_error_preserves_gnu_error_data() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let result = ev.eval_str(
        r#"(condition-case data
               (make-network-process :name "issue944-error" :type 'datagram
                :server t :family 'ipv4 :host 'local :service t :nodelay t :noquery t)
             (error data))"#,
    );
    assert_eq!(
        crate::emacs_core::format_eval_result(&result),
        r#"OK (file-error "Cannot set network option" "Protocol not available" :nodelay t)"#
    );
}

#[test]
fn make_network_process_validates_connection_type_before_name() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let result = ev.eval_str(
        r#"(condition-case data
               (make-network-process :name 17 :type 'bogus)
             (error data))"#,
    );
    assert_eq!(
        crate::emacs_core::format_eval_result(&result),
        r#"OK (error "Unsupported connection type")"#
    );
}

/// The reported failure did not supply :reuseaddr: GNU supplies its default
/// for a server in connect_network_socket (process.c). This row must keep
/// that option absent from the caller's argument list.
#[test]
fn make_network_process_tcp_server_works_without_explicit_reuseaddr() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let result = ev.eval_str(
        r#"(let ((process nil))
             (unwind-protect
                 (progn
                   (setq process
                         (make-network-process :name "neo-tcp-test"
                                               :server t :family 'ipv4
                                               :host 'local :service t
                                               :noquery t))
                   (list (process-status process)
                         (integerp (process-contact process :service))
                         (> (process-contact process :service) 0)
                         (process-contact process :family)
                         (process-query-on-exit-flag process)))
               (if process (delete-process process))))"#,
    );
    assert_eq!(
        crate::emacs_core::format_eval_result(&result),
        "OK (listen t t ipv4 nil)"
    );
}

/// Run the actual server.el startup, authentication-file writer, and status
/// query. Every file/process belongs to this row; dynamic bindings restore
/// the server variables and the hooks installed by server-start.
#[test]
fn server_el_tcp_start_writes_authentication_file_and_reports_running() {
    crate::test_utils::init_test_tracing();
    let result = crate::test_utils::runtime_startup_eval_one(
        r#"(progn
             (require 'server)
             (let* ((directory (make-temp-file "neomacs-issue944-auth-" t))
                    (server-auth-dir directory)
                    (server-name "issue944-test-server")
                    (server-use-tcp t)
                    (server-host nil)
                    (server-port nil)
                    (server-process nil)
                    (server-clients nil)
                    (server-mode nil)
                    (server-stop-automatically nil)
                    (server-auth-key (make-string 64 ?a))
                    (suspend-tty-functions suspend-tty-functions)
                    (delete-frame-functions delete-frame-functions)
                    (kill-emacs-query-functions kill-emacs-query-functions)
                    (kill-emacs-hook kill-emacs-hook)
                    (global-minor-modes global-minor-modes))
               (unwind-protect
                   (let ((before (server-running-p server-name)))
                     (server-start nil t)
                     (list before
                           (process-status server-process)
                           (process-contact server-process :family)
                           (file-exists-p (server--file-name))
                           (with-temp-buffer
                             (insert-file-contents-literally (server--file-name))
                             (goto-char (point-min))
                             (and (looking-at "127\\.0\\.0\\.1:[0-9]+ [0-9]+\n")
                                  (progn
                                    (forward-line 1)
                                    (equal (buffer-substring-no-properties
                                            (point) (point-max))
                                           server-auth-key))))
                           (not (null (server-running-p server-name)))))
                 (when server-process (delete-process server-process))
                 (delete-directory directory t))))"#,
    );
    assert_eq!(result, "OK (nil listen ipv4 t t t)");
}
