use super::*;
use neovm_core::emacs_core::Value;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn daemon_options_use_optional_inline_names_and_gnu_prefixes() {
    for flag in [
        "--daemon",
        "--dae",
        "-daemon",
        "--bg-daemon",
        "-bg-daemon",
        "--daemon=",
    ] {
        let options = parse_option(flag).unwrap();
        assert_eq!(options.mode, DaemonMode::Background, "{flag}");
        assert_eq!(options.name, None);
    }
    assert_eq!(
        parse_option("--fg-daemon=work"),
        Some(Options {
            mode: DaemonMode::Foreground,
            name: Some("work".into())
        })
    );
    assert_eq!(parse_option("--da"), None);
    assert_eq!(parse_option("--fg-dae"), None);
    assert_eq!(parse_option("--daemon-other"), None);
    assert_eq!(parse_option("-daemon=work"), None);
}

#[test]
fn daemon_startup_keeps_action_operands_and_normal_modes_distinct() {
    let startup = super::super::parse_startup_options(
        [
            "neomacs",
            "--eval",
            "\"--daemon=operand\"",
            "--fg-daemon=work",
        ]
        .map(str::to_owned),
    )
    .unwrap();
    assert_eq!(
        startup.daemon,
        Some(Options {
            mode: DaemonMode::Foreground,
            name: Some("work".into())
        })
    );
    assert!(!startup.noninteractive);
    assert_eq!(startup.frontend, super::super::FrontendKind::Tty);
    assert_eq!(
        startup.forwarded_args,
        vec!["neomacs", "--eval", "\"--daemon=operand\""]
    );
    let batch =
        super::super::parse_startup_options(["neomacs", "--batch"].map(str::to_owned)).unwrap();
    assert!(batch.noninteractive && batch.daemon.is_none());
    let ordinary = super::super::parse_startup_options(["neomacs"].map(str::to_owned)).unwrap();
    assert_eq!(ordinary.frontend, super::super::FrontendKind::Gui);
    assert!(ordinary.daemon.is_none());
    let literal =
        super::super::parse_startup_options(["neomacs", "--", "--daemon"].map(str::to_owned))
            .unwrap();
    assert!(literal.daemon.is_none());
    assert_eq!(literal.forwarded_args, vec!["neomacs", "--", "--daemon"]);
}

#[test]
fn daemon_initialized_consumes_a_failing_notifier_and_rejects_retry() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let calls = Arc::new(AtomicUsize::new(0));
    let notified = Arc::clone(&calls);
    eval.configure_daemon(
        None,
        Some(Box::new(move |event| {
            if event == DaemonLifecycleEvent::Initialized
                && notified.fetch_add(1, Ordering::SeqCst) == 0
            {
                Err("I/O error during daemon initialization: fail-once".into())
            } else {
                Ok(())
            }
        })),
    );
    eval.set_variable("after-init-time", Value::T);
    // GNU src/emacs.c marks initialization consumed before reporting I/O
    // failure. A notifier that could succeed on retry must still run once.
    let result = "(condition-case err (daemon-initialized) (error (car (cdr err))))";
    assert_eq!(
        eval.eval_str(result).unwrap().as_utf8_str(),
        Some("I/O error during daemon initialization: fail-once")
    );
    assert_eq!(
        eval.eval_str(result).unwrap().as_utf8_str(),
        Some("The daemon has already been initialized")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(eval.eval_str("(daemonp)").unwrap(), Value::T);
}

#[test]
fn daemon_identity_and_initialization_are_host_owned_and_one_shot() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    assert_eq!(eval.eval_str("(daemonp)").unwrap(), Value::NIL);
    assert!(eval.eval_str("(daemon-initialized)").is_err());
    let calls = Arc::new(AtomicUsize::new(0));
    let notified = Arc::clone(&calls);
    eval.configure_daemon(
        Some("work".into()),
        Some(Box::new(move |event| {
            if event == DaemonLifecycleEvent::Initialized {
                notified.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        })),
    );
    eval.set_variable("after-init-time", Value::NIL);
    assert_eq!(
        eval.eval_str("(daemonp)").unwrap().as_utf8_str(),
        Some("work")
    );
    assert!(eval.eval_str("(daemon-initialized)").is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    eval.set_variable("after-init-time", Value::T);
    assert_eq!(eval.eval_str("(daemon-initialized)").unwrap(), Value::T);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(eval.eval_str("(daemon-initialized)").is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        eval.eval_str("(daemonp)").unwrap().as_utf8_str(),
        Some("work")
    );
    drop(eval);
    let mut unnamed = neovm_core::emacs_core::eval_hook_installers::new_context();
    unnamed.configure_daemon(None, None);
    assert_eq!(unnamed.eval_str("(daemonp)").unwrap(), Value::T);
}

#[test]
#[deny(unused_unsafe)]
fn daemon_prepare_and_startup_run_require_unsafe_single_threaded_contract() {
    // Fails to compile if either `daemon::prepare` or `startup::run` reverts to
    // a safe fn despite mutating the process environment / calling `fork()`.
    // SAFETY: `prepare(None)` returns immediately without touching env or fork.
    let invocation = Invocation::empty(&[]);
    assert!(
        unsafe { prepare(None, &invocation) }
            .expect("None options")
            .is_none()
    );
    if std::hint::black_box(false) {
        // SAFETY: unreachable; exercises `startup::run`'s unsafe signature.
        unsafe {
            super::super::run(super::super::RuntimeMode::Raw);
        }
    }
}

#[cfg(unix)]
#[test]
fn non_standard_fd_rejects_standard_and_malformed_descriptors() {
    use std::ffi::OsStr;

    for raw in ["", "abc", "-1", "0", "1", "2"] {
        assert!(
            NonStandardFd::parse(OsStr::new(raw), "test fd").is_err(),
            "expected rejection for {raw:?}"
        );
    }
    assert_eq!(
        NonStandardFd::parse(OsStr::new("3"), "test fd").unwrap(),
        NonStandardFd(3)
    );
    assert_eq!(
        NonStandardFd::parse(OsStr::new("42"), "test fd").unwrap(),
        NonStandardFd(42)
    );
}

#[cfg(unix)]
#[test]
fn duplicate_fd_above_stderr_relocates_standard_fd_with_cloexec() {
    let duplicated =
        duplicate_fd_above_stderr(libc::STDERR_FILENO, "stderr duplicate").expect("dup stderr");
    assert!(
        duplicated.as_raw_fd() > libc::STDERR_FILENO,
        "duplicated fd {} must exceed STDERR_FILENO",
        duplicated.as_raw_fd()
    );
    let flags = unsafe { libc::fcntl(duplicated.as_raw_fd(), libc::F_GETFD) };
    assert!(flags >= 0, "F_GETFD failed");
    assert_ne!(flags & libc::FD_CLOEXEC, 0, "duplicate must set FD_CLOEXEC");
}

#[cfg(unix)]
#[test]
fn above_stderr_socket_preserves_socketpair_communication() {
    use std::io::{Read, Write};

    let (mut parent, child_stream) = UnixStream::pair().expect("socketpair");
    let child = AboveStderrSocket::from_stream(child_stream).expect("above stderr socket");
    let mut stream = child.into_stream();
    assert!(stream.as_raw_fd() > libc::STDERR_FILENO);
    stream.write_all(b"\n").expect("write ready byte");
    let mut buf = [0u8; 1];
    parent.read_exact(&mut buf).expect("read ready byte");
    assert_eq!(&buf, b"\n");
}

#[cfg(unix)]
#[test]
fn closed_standard_streams_relocate_socket_and_reopen_stdio_via_background_notifier() {
    use std::io::Write;

    const CHILD_ENV: &str = "NEOMACS_DAEMON_TEST_CLOSED_STDIO_CHILD";

    if std::env::var_os(CHILD_ENV).is_none() {
        let exe = std::env::current_exe().expect("current test executable");
        let output = std::process::Command::new(exe)
            .env(CHILD_ENV, "1")
            .args([
                "--exact",
                "startup::daemon::tests::closed_standard_streams_relocate_socket_and_reopen_stdio_via_background_notifier",
                "--test-threads=1",
                "--nocapture",
            ])
            .output()
            .expect("spawn closed-stdio test child");
        assert!(
            output.status.success(),
            "closed-stdio child failed ({}):\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }

    fn run_closed_stdio_child() -> Result<(), String> {
        use std::io::Read;

        for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            // SAFETY: dedicated single-threaded subprocess owns its stdio fds.
            if unsafe { libc::close(fd) } < 0 {
                return Err(format!(
                    "failed to close fd {fd}: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }

        let (parent_stream, child_stream) =
            UnixStream::pair().map_err(|error| format!("socketpair failed: {error}"))?;
        let old_parent_fd = parent_stream.as_raw_fd();
        let old_child_fd = child_stream.as_raw_fd();
        if old_parent_fd > libc::STDERR_FILENO || old_child_fd > libc::STDERR_FILENO {
            return Err(format!(
                "expected socketpair in 0..=2 after closing stdio, got ({old_parent_fd}, {old_child_fd})"
            ));
        }

        let child = AboveStderrSocket::from_stream(child_stream)?;
        let relocated_child_fd = child.as_non_standard_fd().raw();
        if relocated_child_fd <= libc::STDERR_FILENO {
            return Err(format!(
                "relocated child fd {relocated_child_fd} did not exceed STDERR_FILENO"
            ));
        }
        // Verify the old low descriptor slot was closed.
        // SAFETY: `F_GETFD` on a closed descriptor returns -1 with EBADF.
        if unsafe { libc::fcntl(old_child_fd, libc::F_GETFD) } != -1
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::EBADF)
        {
            return Err(format!(
                "old child fd {old_child_fd} was not closed after relocation"
            ));
        }
        // Verify the relocated socket carries FD_CLOEXEC.
        // SAFETY: `relocated_child_fd` is owned by `child`.
        let child_flags = unsafe { libc::fcntl(relocated_child_fd, libc::F_GETFD) };
        if child_flags < 0 || (child_flags & libc::FD_CLOEXEC) == 0 {
            return Err(format!(
                "relocated child fd {relocated_child_fd} missing FD_CLOEXEC (flags={child_flags})"
            ));
        }

        // Relocate parent above stderr too so all three standard descriptors
        // `0..=2` are closed when `background_notifier` opens `/dev/null`.
        let mut parent = AboveStderrSocket::from_stream(parent_stream)?.into_stream();
        for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            // SAFETY: probing whether `fd` is currently closed.
            if unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1 {
                return Err(format!(
                    "expected standard fd {fd} to be closed before background_notifier"
                ));
            }
        }

        let mut notifier = background_notifier(child);
        notifier(DaemonLifecycleEvent::Initialized)?;

        // Confirm stdin/stdout/stderr are all open and inheritable (no FD_CLOEXEC)
        // after `background_notifier` completes and drops its temporary `/dev/null`.
        for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            // SAFETY: probing flags of standard descriptor `fd`.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if flags < 0 {
                return Err(format!(
                    "standard fd {fd} is not open after background_notifier: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if (flags & libc::FD_CLOEXEC) != 0 {
                return Err(format!(
                    "standard fd {fd} unexpectedly has FD_CLOEXEC after background_notifier"
                ));
            }
        }

        let mut ready = [0u8; 1];
        parent
            .read_exact(&mut ready)
            .map_err(|error| format!("failed reading readiness byte: {error}"))?;
        if &ready != b"\n" {
            return Err(format!("unexpected readiness byte: {ready:?}"));
        }
        Ok(())
    }

    // Running inside a dedicated single-threaded subprocess: preserve stderr on
    // a high descriptor for diagnostics, then close stdin/stdout/stderr so
    // `UnixStream::pair()` and `/dev/null` are forced into low slots `0..=2`.
    let diag_fd = duplicate_fd_above_stderr(libc::STDERR_FILENO, "test diagnostics")
        .expect("duplicate stderr for diagnostics");
    let mut diag = std::fs::File::from(diag_fd);

    if let Err(message) = run_closed_stdio_child() {
        let _ = writeln!(diag, "{message}");
        std::process::exit(1);
    }
    std::process::exit(0);
}

#[test]
fn daemon_stopping_event_respects_initialization_order_and_preflight() {
    use neovm_core::emacs_core::eval::ProcessRestartPreflight;
    use std::sync::Mutex;

    // 1. Pre-init kill-emacs MUST NOT send `Stopping` (GNU `daemon_type != -1`).
    let events = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&events);
    let mut pre_init = neovm_core::emacs_core::eval_hook_installers::new_context();
    pre_init.configure_daemon(
        Some("pre".into()),
        Some(Box::new(move |event| {
            log.lock().unwrap().push(event);
            Ok(())
        })),
    );
    let _ = pre_init.eval_str("(kill-emacs 0)");
    assert_eq!(*events.lock().unwrap(), vec![]);
    drop(pre_init);

    // 2. Post-init kill-emacs with failing restart preflight MUST NOT send `Stopping`.
    let events = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&events);
    let mut post_init = neovm_core::emacs_core::eval_hook_installers::new_context();
    post_init.configure_restart_preflight(ProcessRestartPreflight::UnixExecutable {
        argv0: Some("missing-neomacs".into()),
        executable: Some(std::path::PathBuf::from("/nonexistent/neomacs-binary")),
    });
    post_init.configure_daemon(
        Some("post".into()),
        Some(Box::new(move |event| {
            log.lock().unwrap().push(event);
            Ok(())
        })),
    );
    post_init.set_variable("after-init-time", Value::T);
    assert_eq!(
        post_init.eval_str("(daemon-initialized)").unwrap(),
        Value::T
    );
    assert!(post_init.eval_str("(kill-emacs 0 t)").is_err());
    assert_eq!(
        *events.lock().unwrap(),
        vec![DaemonLifecycleEvent::Initialized]
    );

    // 3. Normal post-init kill-emacs sends `Stopping` BEFORE `kill-emacs-hook`
    //    and sends it at most once even if the hook re-enters `kill-emacs`.
    post_init
        .eval_str(
            "(progn \
               (fset 'run-hook-query-error-with-timeout \
                     (lambda (hook) (mapc #'funcall (symbol-value hook)))) \
               (setq kill-emacs-hook \
                     (list (lambda () (setq daemon-hook-ran t) (kill-emacs 0)))))",
        )
        .unwrap();
    let _ = post_init.eval_str("(kill-emacs 0)");
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            DaemonLifecycleEvent::Initialized,
            DaemonLifecycleEvent::Stopping
        ]
    );
    assert_eq!(post_init.eval_str("daemon-hook-ran").unwrap(), Value::T);
}

#[cfg(unix)]
#[test]
fn systemd_notify_socket_addr_parsing_and_datagram_delivery() {
    use std::ffi::OsStr;
    use std::os::unix::net::UnixDatagram;

    assert_eq!(systemd::NotifySocketAddr::parse(OsStr::new("")), None);
    assert_eq!(systemd::NotifySocketAddr::parse(OsStr::new("/")), None);
    assert_eq!(systemd::NotifySocketAddr::parse(OsStr::new("@")), None);
    assert_eq!(
        systemd::NotifySocketAddr::parse(OsStr::new("relative/notify.sock")),
        None
    );
    assert_eq!(
        systemd::NotifySocketAddr::parse(OsStr::new("/run/systemd/notify")),
        Some(systemd::NotifySocketAddr::Pathname(
            std::path::PathBuf::from("/run/systemd/notify")
        ))
    );

    // Pathname datagram delivery (`READY=1` and `STOPPING=1`).
    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("notify.sock");
    let server = UnixDatagram::bind(&sock_path).expect("bind pathname notify socket");
    server
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .expect("timeout");
    let addr = systemd::NotifySocketAddr::parse(sock_path.as_os_str()).expect("pathname addr");

    systemd::send_to(&addr, systemd::SdNotifyState::Ready).expect("send READY=1");
    let mut buf = [0u8; 64];
    let len = server.recv(&mut buf).expect("recv READY=1");
    assert_eq!(&buf[..len], b"READY=1");

    systemd::send_to(&addr, systemd::SdNotifyState::Stopping).expect("send STOPPING=1");
    let len = server.recv(&mut buf).expect("recv STOPPING=1");
    assert_eq!(&buf[..len], b"STOPPING=1");

    // Linux abstract namespace socket (`@...`).
    #[cfg(target_os = "linux")]
    {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::SocketAddr;

        let abstract_name = format!("neomacs-sd-notify-unit-test-{}", std::process::id());
        let raw_env = format!("@{abstract_name}");
        let parsed = systemd::NotifySocketAddr::parse(OsStr::new(&raw_env)).expect("abstract addr");
        assert_eq!(
            parsed,
            systemd::NotifySocketAddr::Abstract(abstract_name.as_bytes().to_vec())
        );
        let sock_addr = SocketAddr::from_abstract_name(abstract_name.as_bytes()).expect("addr");
        let abs_server = UnixDatagram::bind_addr(&sock_addr).expect("bind abstract socket");
        abs_server
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .expect("timeout");

        systemd::send_to(&parsed, systemd::SdNotifyState::Ready).expect("send abstract READY=1");
        let len = abs_server.recv(&mut buf).expect("recv abstract READY=1");
        assert_eq!(&buf[..len], b"READY=1");

        systemd::send_to(&parsed, systemd::SdNotifyState::Stopping)
            .expect("send abstract STOPPING=1");
        let len = abs_server.recv(&mut buf).expect("recv abstract STOPPING=1");
        assert_eq!(&buf[..len], b"STOPPING=1");
    }
}
