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
        Some(Box::new(move || {
            if notified.fetch_add(1, Ordering::SeqCst) == 0 {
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
        Some(Box::new(move || {
            notified.fetch_add(1, Ordering::SeqCst);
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
