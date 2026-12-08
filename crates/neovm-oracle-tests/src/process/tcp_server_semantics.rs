//! Issue #944: portable TCP listener defaults and real server.el lifecycle.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[cfg(target_os = "linux")]
#[test]
fn oracle_network_socket_option_os_error_preserves_gnu_error_data() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    crate::common::assert_oracle_parity_expect(
        r#"(condition-case data
               (make-network-process :name "issue944-error" :type 'datagram
                :server t :family 'ipv4 :host 'local :service t :nodelay t :noquery t)
             (error data))"#,
        expect_test::expect![[
            r#""OK (file-error \"Cannot set network option\" \"Protocol not available\" :nodelay t)""#
        ]],
    );
}

#[test]
fn oracle_network_connection_type_error_precedes_invalid_name() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    crate::common::assert_oracle_parity_expect(
        r#"(condition-case data
               (make-network-process :name 17 :type 'bogus)
             (error data))"#,
        expect_test::expect![[r#""OK (error \"Unsupported connection type\")""#]],
    );
}

// Linux accepts SO_BROADCAST on a TCP socket; native WinSock rejects it.
// Keep this full seven-option transcript on the platform it was attested on.
#[cfg(target_os = "linux")]
#[test]
fn oracle_linux_tcp_server_default_reuseaddr_and_options() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    crate::common::assert_oracle_parity_expect(
        r#"(let ((p (make-network-process :name "issue944-options" :server t
                       :family 'ipv4 :host 'local :service t :noquery t)))
             (unwind-protect
                 (list (process-status p)
                       (integerp (process-contact p :service))
                       (> (process-contact p :service) 0)
                       (mapcar
                        (lambda (option)
                          (list (set-network-process-option p option t)
                                (process-contact p option)
                                (set-network-process-option p option nil)
                                (process-contact p option)))
                        '(:broadcast :dontroute :keepalive :linger
                          :oobinline :reuseaddr :nodelay)))
               (delete-process p)))"#,
        expect_test::expect![[
            r#""OK (listen t t ((t t t nil) (t t t nil) (t t t nil) (t t t nil) (t t t nil) (t t t nil) (t t t nil)))""#
        ]],
    );
}

#[test]
fn oracle_server_el_tcp_auth_file_and_running_lifecycle() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    crate::common::assert_oracle_parity_expect(
        r#"(progn
             (require 'server)
             (let* ((directory (make-temp-file "issue944-oracle-" t))
                    (server-auth-dir directory) (server-use-tcp t)
                    (server-name "issue944-oracle") (server-port nil)
                    (server-host nil) (server-process nil) (server-clients nil)
                    (server-auth-key (make-string 64 ?a))
                    (path (expand-file-name server-name directory)))
               (unwind-protect
                   (let ((before (server-running-p server-name)))
                     (server-start nil t)
                     (let ((during
                            (list (process-status server-process)
                                  (process-contact server-process :family)
                                  (file-exists-p path)
                                  (= (length (process-get server-process :auth-key)) 64)
                                  (not (null (server-running-p server-name))))))
                       (server-stop 'noframe)
                       (list before during (null server-process)
                             (not (file-exists-p path)))))
                 (ignore-errors (server-stop 'noframe))
                 (delete-directory directory t))))"#,
        expect_test::expect![[r#""OK (nil (listen ipv4 t t t) t t)""#]],
    );
}
