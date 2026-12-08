//! Issue #944: native Windows capabilities and socket options.
//!
//! These expectations come from the pinned GNU source, not an attested
//! Windows GNU run. The socket rows use real loopback sockets and the same
//! subrs used by server.el; they do not require the generated Lisp tree.

#[cfg(windows)]
fn eval_network_form(src: &str) -> String {
    let mut ev = crate::test_utils::new_context();
    let result = ev.eval_str(src);
    crate::emacs_core::format_eval_result(&result)
}

/// GNU process.c adds local/seqpacket only behind their HAVE_* macros;
/// ms-w32.h defines BROKEN_DATAGRAM_SOCKETS, excluding datagram as well.
#[cfg(windows)]
#[test]
fn windows_network_subfeatures_match_native_gnu_capabilities() {
    crate::test_utils::init_test_tracing();
    let result = eval_network_form(
        r#"(list (featurep 'make-network-process '(:family local))
                 (featurep 'make-network-process '(:type seqpacket))
                 (featurep 'make-network-process '(:type datagram))
                 (get 'make-network-process 'subfeatures))"#,
    );
    assert_eq!(
        result,
        "OK (nil nil nil (:nodelay :reuseaddr :oobinline :linger :keepalive :dontroute :broadcast (:server t) (:service t) (:family ipv6) (:family ipv4) (:nowait t)))"
    );
}

#[cfg(windows)]
#[test]
fn windows_forced_local_family_keeps_gnu_unknown_address_family_error() {
    crate::test_utils::init_test_tracing();
    let result = eval_network_form(
        r#"(condition-case error-data
                 (make-network-process :name "issue944-forced-local"
                                       :family 'local :server nil :noquery t
                                       :service "issue944-unused-socket")
               (error error-data))"#,
    );
    assert_eq!(result, r#"OK (error "Unknown address family")"#);
}

/// GNU checks supported connection types before requiring :name. Native
/// Windows excludes both types, even if the OS can create UDP sockets.
#[cfg(windows)]
#[test]
fn windows_network_unsupported_types_keep_gnu_error_precedence() {
    crate::test_utils::init_test_tracing();
    for socket_type in ["datagram", "seqpacket"] {
        for name in ["", ":name 17"] {
            let result = eval_network_form(&format!(
                r#"(condition-case error-data
                         (make-network-process {name} :type '{socket_type})
                       (error error-data))"#,
            ));
            assert_eq!(
                result, r#"OK (error "Unsupported connection type")"#,
                "{name} :type {socket_type}"
            );
        }
    }
}

/// The six options WinSock accepts on TCP exercise constructor and setter.
/// SO_BROADCAST is recognized but rejected by the TCP provider with an OS
/// error, including when the setter's NO-ERROR argument is non-nil.
#[cfg(windows)]
#[test]
fn windows_network_supported_options_work_in_constructor_and_setter() {
    crate::test_utils::init_test_tracing();
    for (option, value) in [
        (":dontroute", "t"),
        (":keepalive", "t"),
        (":linger", "0"),
        (":oobinline", "t"),
        (":reuseaddr", "nil"),
        (":nodelay", "t"),
    ] {
        let result = eval_network_form(&format!(
            r#"(let ((process nil))
                 (unwind-protect
                     (progn
                       (setq process
                             (make-network-process
                              :name "issue944-options" :server t
                              :family 'ipv4 :host 'local :service t
                              :noquery t {option} {value}))
                       (list (process-status process)
                             (process-contact process {option})
                             (set-network-process-option process {option} nil)
                             (process-contact process {option})))
                   (if process (delete-process process))))"#,
        ));
        assert_eq!(result, format!("OK (listen {value} t nil)"), "{option}");
    }
    let result = eval_network_form(
        r#"(let ((p nil))
             (unwind-protect
                 (list
                  (condition-case data
                      (make-network-process :name "issue944-broadcast-ctor"
                       :server t :family 'ipv4 :host 'local :service t
                       :broadcast t :noquery t)
                    (file-error (list (car data) (nth 1 data) (nth 3 data) (nth 4 data))))
                  (progn
                    (setq p (make-network-process :name "issue944-broadcast-set"
                             :server t :family 'ipv4 :host 'local :service t :noquery t))
                    (condition-case data
                        (set-network-process-option p :broadcast t t)
                      (file-error (list (car data) (nth 1 data) (nth 3 data) (nth 4 data)))))
                  (process-contact p :broadcast))
               (if p (delete-process p))))"#,
    );
    assert_eq!(
        result,
        r#"OK ((file-error "Cannot set network option" :broadcast t) (file-error "Cannot set network option" :broadcast t) nil)"#
    );
}

#[cfg(windows)]
#[test]
fn windows_server_el_defaults_to_tcp_without_a_local_socket_directory() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        crate::test_utils::runtime_startup_eval_one(
            "(progn (require 'server) (list server-use-tcp server-socket-dir))"
        ),
        "OK (t nil)"
    );
}
