#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Pipe-stdio child creation: session isolation (issue #132), descriptor
//! wiring, environment and working-directory semantics, output draining,
//! and the `posix_spawn` engine selection.

use super::{ChildCommand, ChildStdio, LaunchDriver, SessionPolicy, SpawnedChildIo};
use std::io::{Read, Write};

fn sh(script: &str) -> ChildCommand {
    let mut command = ChildCommand::new("sh");
    command.arg("-c").arg(script);
    command
}

/// Regression test for issue #132: every spawned pipe-stdio child must live
/// in its own *session* (`setsid`) -- its own process group AND no
/// controlling terminal.  The process group stops a child's SIGTSTP/SIGTTOU
/// from suspending the editor (the suspend); the lack of a controlling
/// terminal stops an interactive `bash -i` from being SIGTTOU/SIGTTIN-stopped
/// as a background process group, which would wedge a synchronous
/// `call-process` forever (the hang).
#[test]
fn child_runs_in_its_own_session() {
    let parent_pgid = unsafe { libc::getpgrp() };
    let parent_sid = unsafe { libc::getsid(0) };
    let mut child = sh("sleep 1")
        .stdin(ChildStdio::Null)
        .stdout(ChildStdio::Null)
        .stderr(ChildStdio::Null)
        .spawn()
        .expect("spawn child");
    let pid = child.id() as libc::pid_t;
    // Read the child's process group + session while it is still alive.
    let child_pgid = unsafe { libc::getpgid(pid) };
    let child_sid = unsafe { libc::getsid(pid) };
    let _ = child.kill();
    let _ = child.wait();
    assert!(child_pgid > 0, "getpgid failed for live child");
    assert_ne!(
        child_pgid, parent_pgid,
        "child shares the editor's process group; its SIGTSTP/SIGTTOU could suspend neomacs (#132 suspend)"
    );
    assert_eq!(
        child_pgid, pid,
        "isolated child should lead its own process group"
    );
    assert!(child_sid > 0, "getsid failed for live child");
    #[cfg(target_os = "macos")]
    {
        // GNU's Darwin non-PTY vfork path cannot call setsid; it detaches the
        // controlling tty and leads a new process group in the parent's
        // session (`src/callproc.c:1527-1571`, `src/process.c:2121-2138`).
        assert_eq!(
            child_sid, parent_sid,
            "Darwin vfork child keeps the editor's session but must not share its group"
        );
    }
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(
            child_sid, pid,
            "isolated child should lead its own session (setsid)"
        );
        assert_ne!(
            child_sid, parent_sid,
            "child shares the editor's session/controlling terminal (#132 hang)"
        );
    }
}

/// The explicit fork driver (used for PTY children and fallback) carries
/// the same session isolation.
#[test]
fn fork_exec_driver_keeps_the_session_isolation() {
    let parent_sid = unsafe { libc::getsid(0) };
    let mut command = sh("sleep 1");
    command
        .stdin(ChildStdio::Null)
        .stdout(ChildStdio::Null)
        .stderr(ChildStdio::Null)
        .force_session_policy(SessionPolicy::NewSession)
        .force_driver(LaunchDriver::ForkExec);
    let mut child = command.spawn().expect("spawn forked child");
    let pid = child.id() as libc::pid_t;
    let child_sid = unsafe { libc::getsid(pid) };
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(child_sid, pid, "forked child should lead its own session");
    assert_ne!(child_sid, parent_sid);
}

#[test]
fn default_pipe_driver_avoids_fork_page_copy_where_supported() {
    let expected = if cfg!(all(target_os = "linux", target_env = "gnu")) {
        LaunchDriver::PosixSpawn
    } else if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        LaunchDriver::Vfork
    } else {
        LaunchDriver::ForkExec
    };
    assert_eq!(
        ChildCommand::default_pipe_driver_for_test(),
        expected,
        "pipe children must use posix_spawn or vfork, never classic fork, where supported (issue #1030)"
    );
}

fn test_drivers() -> Vec<Option<LaunchDriver>> {
    let mut drivers = vec![None, Some(LaunchDriver::ForkExec)];
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    drivers.push(Some(LaunchDriver::Vfork));
    drivers
}

#[test]
fn output_captures_both_streams_and_the_exit_status() {
    let output = sh("printf out; printf err >&2; exit 3")
        .output()
        .expect("run child");
    assert_eq!(output.stdout, b"out");
    assert_eq!(output.stderr, b"err");
    assert_eq!(output.status.code(), Some(3));
}

#[test]
#[cfg(unix)]
fn externally_reaped_child_permanently_revokes_signal_authority() {
    // A competing exact-PID reaper violates the owner contract. Subsequent
    // waits must not revive a handle whose loss has already been observed.
    for driver in test_drivers() {
        let mut command = sh("exit 0");
        if let Some(driver) = driver {
            command.force_driver(driver);
        }
        let mut child = command.spawn().unwrap();
        let mut status = 0;
        assert_eq!(
            unsafe { libc::waitpid(child.id() as i32, &mut status, 0) },
            child.id() as i32
        );
        assert_eq!(
            child.try_wait().unwrap_err().raw_os_error(),
            Some(libc::ECHILD)
        );
        assert_eq!(child.kill().unwrap_err().raw_os_error(), Some(libc::ECHILD));
        assert_eq!(child.wait().unwrap_err().raw_os_error(), Some(libc::ECHILD));
        assert_eq!(child.kill().unwrap_err().raw_os_error(), Some(libc::ECHILD));
    }
}

#[test]
#[cfg(unix)]
fn interruptible_output_reaps_the_exact_child_even_without_open_output_pipes() {
    for script in ["exec sleep 3600", "exec 1>&- 2>&-; exec sleep 3600"] {
        for piped in [false, true] {
            let mut command = sh(script);
            command
                .stdin(ChildStdio::Null)
                .stdout(if piped {
                    ChildStdio::Piped
                } else {
                    ChildStdio::Null
                })
                .stderr(if piped {
                    ChildStdio::Piped
                } else {
                    ChildStdio::Null
                });
            let child = command.spawn().unwrap();
            let pid = child.id() as libc::pid_t;
            let mut polls = 0;
            let start = std::time::Instant::now();
            let error = child
                .wait_with_output_interruptible(|step| match step {
                    super::InterruptibleWaitStep::Attention => {
                        polls += 1;
                        if polls < 2 {
                            Ok(())
                        } else {
                            Err(std::io::ErrorKind::Interrupted.into())
                        }
                    }
                    super::InterruptibleWaitStep::OsBlock(block) => {
                        block();
                        Ok(())
                    }
                })
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            let mut status = 0;
            // SAFETY: this read-only WNOHANG probe must find no waitable child;
            // the synchronous owner already killed AND reaped it.
            assert_eq!(
                unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
        }
    }
}

/// The synchronous wait wakes on the child's exit, not on a timer: a fixed
/// nap after the pipes closed charged every `call-process` its full length
/// (magit-status ran ~23 of them per refresh, 10 ms each).
#[test]
#[cfg(target_os = "linux")]
fn exit_wake_fd_becomes_readable_when_the_child_exits() {
    use std::os::fd::AsRawFd;

    let poll = |fd: libc::c_int, timeout: libc::c_int| {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialized pollfd.
        unsafe { libc::poll(&mut pfd, 1, timeout) }
    };
    let mut child = ChildCommand::new("cat")
        .stdin(ChildStdio::Piped)
        .stdout(ChildStdio::Null)
        .stderr(ChildStdio::Null)
        .spawn()
        .expect("spawn cat");
    assert!(child.try_wait().expect("try_wait").is_none());
    let exit = super::exit_wake_fd(&child).expect("pidfd for an unreaped child");
    assert_eq!(poll(exit.as_raw_fd(), 0), 0, "cat is still running");
    drop(child.stdin.take());
    assert_eq!(poll(exit.as_raw_fd(), 10_000), 1, "exit wakes the poll");
    assert!(child.try_wait().expect("try_wait").unwrap().success());
}

#[test]
#[cfg(unix)]
fn interruptible_output_collects_a_child_that_outlives_its_pipes() {
    let child = sh("exec 1>&- 2>&-; sleep 0.2; exit 7")
        .stdin(ChildStdio::Null)
        .stdout(ChildStdio::Piped)
        .stderr(ChildStdio::Piped)
        .spawn()
        .unwrap();
    let output = child
        .wait_with_output_interruptible(|step| {
            if let super::InterruptibleWaitStep::OsBlock(block) = step {
                block();
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
}

#[test]
fn output_defaults_stdin_to_closed() {
    // `cat` sees immediate EOF on a closed stdin instead of blocking.
    let output = ChildCommand::new("cat").output().expect("run cat");
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
}

#[test]
fn piped_stdin_reaches_the_child() {
    let mut child = ChildCommand::new("cat")
        .stdin(ChildStdio::Piped)
        .stdout(ChildStdio::Piped)
        .stderr(ChildStdio::Null)
        .spawn()
        .expect("spawn cat");
    let mut stdin = child.stdin.take().expect("piped stdin");
    stdin
        .write_all(b"hello through the pipe")
        .expect("write stdin");
    drop(stdin);
    let output = child.wait_with_output().expect("collect output");
    assert_eq!(output.stdout, b"hello through the pipe");
    assert!(output.status.success());
}

/// Both pipes are drained concurrently: a child that fills stderr past the
/// pipe buffer while stdout is still being read must not deadlock.
#[test]
fn wait_with_output_drains_both_pipes_past_the_pipe_buffer() {
    let chunk = "x".repeat(4096);
    let script = format!(
        "i=0; while [ $i -lt 64 ]; do printf '{chunk}' >&2; printf '{chunk}'; i=$((i+1)); done"
    );
    let output = sh(&script).output().expect("run child");
    assert_eq!(output.stdout.len(), 64 * 4096);
    assert_eq!(output.stderr.len(), 64 * 4096);
    assert!(output.status.success());
}

#[test]
fn stdout_can_be_redirected_to_a_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("captured");
    let file = std::fs::File::create(&path).expect("create capture file");
    let status = sh("printf into-file")
        .stdout(ChildStdio::from(file))
        .stderr(ChildStdio::Null)
        .spawn()
        .expect("spawn")
        .wait()
        .expect("wait");
    assert!(status.success());
    assert_eq!(
        std::fs::read(&path).expect("read capture file"),
        b"into-file"
    );
}

#[test]
fn stdout_can_be_a_pipe_writer_shared_with_stderr() {
    let (mut reader, writer) = os_pipe::pipe().expect("pipe");
    let stderr_writer = writer.try_clone().expect("dup writer");
    let mut child = sh("printf one; printf two >&2")
        .stdout(writer)
        .stderr(stderr_writer)
        .spawn()
        .expect("spawn");
    // The child holds the only remaining write ends; EOF follows its exit.
    let mut collected = String::new();
    reader
        .read_to_string(&mut collected)
        .expect("read shared pipe");
    assert!(child.wait().expect("wait").success());
    assert_eq!(collected, "onetwo");
}

#[test]
fn working_directory_is_honored() {
    let dir = tempfile::tempdir().expect("tempdir");
    let canonical = dir.path().canonicalize().expect("canonical tempdir");
    let output = sh("pwd").current_dir(&canonical).output().expect("run pwd");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        canonical.to_string_lossy()
    );
}

#[test]
fn missing_working_directory_is_a_spawn_error() {
    let error = sh("true")
        .current_dir("/nonexistent/neomacs-spawn-test")
        .output()
        .expect_err("spawn into a missing directory must fail");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn environment_is_inherited_unless_cleared() {
    // SAFETY: test-only; no other thread reads the environment concurrently.
    unsafe { std::env::set_var("NEOMACS_SPAWN_TEST_INHERITED", "yes") };
    let output = sh("printf \"$NEOMACS_SPAWN_TEST_INHERITED\"")
        .output()
        .expect("run child");
    assert_eq!(output.stdout, b"yes");

    let output = sh("printf \"[$NEOMACS_SPAWN_TEST_INHERITED]\"")
        .env_clear()
        .output()
        .expect("run child");
    assert_eq!(output.stdout, b"[]");
}

#[test]
fn environment_edits_apply_over_the_inherited_environment() {
    // SAFETY: test-only; no other thread reads the environment concurrently.
    unsafe { std::env::set_var("NEOMACS_SPAWN_TEST_REMOVED", "still-here") };
    let output = sh("printf \"$NEOMACS_SPAWN_TEST_SET|$NEOMACS_SPAWN_TEST_REMOVED\"")
        .env("NEOMACS_SPAWN_TEST_SET", "set-value")
        .env_remove("NEOMACS_SPAWN_TEST_REMOVED")
        .output()
        .expect("run child");
    assert_eq!(output.stdout, b"set-value|");
}

#[test]
fn a_cleared_environment_only_contains_the_edits() {
    let output = ChildCommand::new("env")
        .env_clear()
        .env("ONLY_ONE", "1")
        .env("ONLY_TWO", "2")
        .output()
        .expect("run env");
    let mut lines: Vec<&str> = std::str::from_utf8(&output.stdout)
        .expect("utf8")
        .lines()
        .collect();
    lines.sort_unstable();
    assert_eq!(lines, ["ONLY_ONE=1", "ONLY_TWO=2"]);
}

/// A `PATH` set for the child resolves a bare program name, as it does with
/// `std::process::Command`.
#[test]
fn a_child_path_resolves_a_bare_program_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("neomacs-spawn-probe");
    std::fs::write(&script, "#!/bin/sh\nprintf found-on-child-path\n").expect("write script");
    let mut permissions = std::fs::metadata(&script).expect("metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&script, permissions).expect("chmod");

    let output = ChildCommand::new("neomacs-spawn-probe")
        .env("PATH", dir.path())
        .output()
        .expect("run probe via child PATH");
    assert_eq!(output.stdout, b"found-on-child-path");
}

#[test]
fn a_missing_program_is_not_found_and_leaves_no_child() {
    let error = ChildCommand::new("/nonexistent/neomacs-spawn-missing")
        .output()
        .expect_err("missing program must fail to spawn");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn an_argument_with_an_interior_nul_is_rejected() {
    let error = ChildCommand::new("sh")
        .arg("-c")
        .arg("printf a\0b")
        .output()
        .expect_err("interior NUL must be rejected");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn try_wait_reports_running_then_exited() {
    let mut child = ChildCommand::new("cat")
        .stdin(ChildStdio::Piped)
        .stdout(ChildStdio::Null)
        .stderr(ChildStdio::Null)
        .spawn()
        .expect("spawn cat");
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "cat waiting on stdin must still be running"
    );
    drop(child.stdin.take());
    let status = child.wait().expect("wait");
    assert!(status.success());
    assert_eq!(
        child.try_wait().expect("try_wait after wait"),
        Some(status),
        "a reaped child reports its cached status"
    );
}

#[test]
fn kill_after_reaping_is_a_no_op() {
    let mut child = sh("exit 0")
        .stdin(ChildStdio::Null)
        .stdout(ChildStdio::Null)
        .stderr(ChildStdio::Null)
        .spawn()
        .expect("spawn");
    child.wait().expect("wait");
    child
        .kill()
        .expect("kill after wait must not signal a possibly reused pid");
}

#[test]
fn signals_the_editor_ignores_are_default_in_the_child() {
    // The editor ignores SIGPIPE (Rust's runtime does so at startup); the
    // child must not inherit that or `yes | head` style pipelines never end.
    let output = sh("trap - PIPE; yes | head -c 1 >/dev/null; printf done")
        .output()
        .expect("run child");
    assert_eq!(output.stdout, b"done");
    assert!(output.status.success());
}

#[test]
fn all_pipe_drivers_capture_output_environment_and_cwd() {
    let dir = tempfile::tempdir().expect("tempdir");
    let canonical = dir.path().canonicalize().expect("canonical tempdir");
    for driver in test_drivers() {
        let mut command = sh("printf '%s|%s' \"$NEOMACS_DRIVER_PROBE\" \"$(pwd)\"");
        command
            .env("NEOMACS_DRIVER_PROBE", "ok")
            .current_dir(&canonical)
            .stdin(ChildStdio::Null)
            .stdout(ChildStdio::Piped)
            .stderr(ChildStdio::Piped);
        if let Some(driver) = driver {
            command.force_driver(driver);
        }
        let output = command
            .output()
            .unwrap_or_else(|error| panic!("driver {driver:?} failed to capture output: {error}"));
        assert!(output.status.success(), "driver {driver:?}");
        assert_eq!(
            output.stdout,
            format!("ok|{}", canonical.to_string_lossy()).as_bytes(),
            "driver {driver:?}"
        );
        assert!(output.stderr.is_empty(), "driver {driver:?}");
    }
}

#[test]
fn all_pipe_drivers_wire_piped_stdin_and_stdout() {
    for driver in test_drivers() {
        let mut command = ChildCommand::new("cat");
        command
            .stdin(ChildStdio::Piped)
            .stdout(ChildStdio::Piped)
            .stderr(ChildStdio::Null);
        if let Some(driver) = driver {
            command.force_driver(driver);
        }
        let mut child = command
            .spawn()
            .unwrap_or_else(|error| panic!("driver {driver:?} failed to spawn cat: {error}"));
        let mut stdin = child.stdin.take().expect("piped stdin");
        stdin
            .write_all(b"hello through the typed driver")
            .expect("write stdin");
        drop(stdin);
        let output = child.wait_with_output().expect("collect output");
        assert!(output.status.success(), "driver {driver:?}");
        assert_eq!(
            output.stdout, b"hello through the typed driver",
            "driver {driver:?}"
        );
    }
}

#[test]
fn all_pipe_drivers_report_spawn_errors_with_typed_kinds_and_errno() {
    for driver in test_drivers() {
        let mut missing = ChildCommand::new("/nonexistent/neomacs-spawn-missing");
        missing.stdout(ChildStdio::Null).stderr(ChildStdio::Null);
        if let Some(driver) = driver {
            missing.force_driver(driver);
        }
        let error = missing
            .spawn()
            .err()
            .expect("missing absolute program must fail");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "driver {driver:?}"
        );
        assert_eq!(
            error.raw_os_error(),
            Some(libc::ENOENT),
            "driver {driver:?}"
        );

        let mut bare_missing = ChildCommand::new("neomacs-spawn-missing-bare-program");
        bare_missing
            .stdout(ChildStdio::Null)
            .stderr(ChildStdio::Null);
        if let Some(driver) = driver {
            bare_missing.force_driver(driver);
        }
        let error = bare_missing
            .spawn()
            .err()
            .expect("missing bare program must fail");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "driver {driver:?}"
        );

        let mut nul = sh("true");
        nul.arg("bad\0argument");
        if let Some(driver) = driver {
            nul.force_driver(driver);
        }
        let error = nul.spawn().err().expect("NUL argument must fail");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::InvalidInput,
            "driver {driver:?}"
        );

        let mut missing_cwd = sh("true");
        missing_cwd
            .current_dir("/nonexistent/neomacs-spawn-test")
            .stdin(ChildStdio::Null)
            .stdout(ChildStdio::Null)
            .stderr(ChildStdio::Null);
        if let Some(driver) = driver {
            missing_cwd.force_driver(driver);
        }
        let error = missing_cwd
            .spawn()
            .err()
            .expect("missing working directory must fail");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "driver {driver:?}"
        );
    }
}

#[test]
fn child_path_relative_entries_resolve_against_the_child_cwd() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("create bin");
    let script = bin.join("neomacs-spawn-relative-probe");
    std::fs::write(&script, "#!/bin/sh\nprintf relative-cwd-path\n").expect("write script");
    let mut permissions = std::fs::metadata(&script).expect("metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&script, permissions).expect("chmod");
    for driver in test_drivers() {
        let mut command = ChildCommand::new("neomacs-spawn-relative-probe");
        command
            .env("PATH", "bin")
            .current_dir(dir.path())
            .stdin(ChildStdio::Null)
            .stdout(ChildStdio::Piped)
            .stderr(ChildStdio::Piped);
        if let Some(driver) = driver {
            command.force_driver(driver);
        }
        let output = command.output().expect("run probe via relative child PATH");
        assert!(output.status.success(), "driver {driver:?}");
        assert_eq!(output.stdout, b"relative-cwd-path", "driver {driver:?}");
    }
}

#[test]
fn detached_process_group_policy_isolates_without_a_new_session() {
    let parent_sid = unsafe { libc::getsid(0) };
    let mut drivers = vec![LaunchDriver::ForkExec];
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    drivers.push(LaunchDriver::Vfork);
    for driver in drivers {
        let mut command = sh("sleep 1");
        command
            .stdin(ChildStdio::Null)
            .stdout(ChildStdio::Null)
            .stderr(ChildStdio::Null)
            .force_driver(driver)
            .force_session_policy(SessionPolicy::DetachedProcessGroup);
        let mut child = command.spawn().expect("spawn detached-group child");
        let pid = child.id() as libc::pid_t;
        let child_pgid = unsafe { libc::getpgid(pid) };
        let child_sid = unsafe { libc::getsid(pid) };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            child_pgid, pid,
            "driver {driver:?} should lead its own group"
        );
        assert_eq!(
            child_sid, parent_sid,
            "driver {driver:?} should match GNU's Darwin vfork fallback (detached tty, inherited session)"
        );
    }
}

#[test]
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn vfork_driver_spawns_after_retaining_a_large_touched_heap() {
    let mut heap = vec![0u8; 64 * 1024 * 1024];
    for page in heap.chunks_mut(4096) {
        page[0] = 1;
    }
    let started = std::time::Instant::now();
    for _ in 0..8 {
        let mut command = ChildCommand::new("true");
        command
            .stdin(ChildStdio::Null)
            .stdout(ChildStdio::Null)
            .stderr(ChildStdio::Null)
            .force_driver(LaunchDriver::Vfork);
        let mut child = command.spawn().expect("vfork child");
        assert!(child.wait().expect("wait").success());
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "vfork launches after retaining a touched heap must not copy page tables"
    );
    std::hint::black_box(heap[0]);
}

struct SigActionGuard {
    saved: Vec<(libc::c_int, libc::sigaction)>,
}

impl SigActionGuard {
    fn ignore(signals: &[libc::c_int]) -> Self {
        let mut saved = Vec::with_capacity(signals.len());
        // SAFETY: `libc::sigaction` is a C POD struct; zero-init clears `sa_flags`.
        let mut ign: libc::sigaction = unsafe { std::mem::zeroed() };
        ign.sa_sigaction = libc::SIG_IGN;
        // SAFETY: `ign.sa_mask` is a valid writable `sigset_t`.
        assert_eq!(unsafe { libc::sigemptyset(&mut ign.sa_mask) }, 0);
        for &sig in signals {
            // SAFETY: `old` is a C POD out-pointer initialized by `sigaction`.
            let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: `sig` is a valid catchable signal; `&ign` and `&mut old` are valid.
            assert_eq!(unsafe { libc::sigaction(sig, &ign, &mut old) }, 0);
            saved.push((sig, old));
        }
        Self { saved }
    }
}

impl Drop for SigActionGuard {
    fn drop(&mut self) {
        for (sig, old) in self.saved.drain(..).rev() {
            // SAFETY: restoring previously queried `sigaction` for `sig`.
            unsafe {
                libc::sigaction(sig, &old, std::ptr::null_mut());
            }
        }
    }
}

struct SigMaskGuard {
    old: libc::sigset_t,
}

impl SigMaskGuard {
    fn block(signals: &[libc::c_int]) -> Self {
        let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        let mut old = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: `set` and `old` are valid stack `sigset_t` buffers;
        // `pthread_sigmask` is well-defined even in multithreaded processes.
        unsafe {
            assert_eq!(libc::sigemptyset(set.as_mut_ptr()), 0);
            for &sig in signals {
                assert_eq!(libc::sigaddset(set.as_mut_ptr(), sig), 0);
            }
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), old.as_mut_ptr()),
                0
            );
            Self {
                old: old.assume_init(),
            }
        }
    }
}

impl Drop for SigMaskGuard {
    fn drop(&mut self) {
        // SAFETY: `self.old` was initialized by `pthread_sigmask` in `block`.
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.old, std::ptr::null_mut());
        }
    }
}

fn assert_child_dies_from_signal(driver: Option<LaunchDriver>, sig: libc::c_int) {
    use std::os::unix::process::ExitStatusExt;

    let mut command = ChildCommand::new("sleep");
    command
        .arg("60")
        .stdin(ChildStdio::Null)
        .stdout(ChildStdio::Null)
        .stderr(ChildStdio::Null);
    if let Some(driver) = driver {
        command.force_driver(driver);
    }
    let mut child = command.spawn().expect("spawn sleep");
    let pid = child.id() as libc::pid_t;
    // SAFETY: `pid` is our newly spawned child process.
    assert_eq!(unsafe { libc::kill(pid, sig) }, 0, "kill({pid}, {sig})");

    let mut exited = None;
    for _ in 0..40 {
        if let Some(status) = child.try_wait().expect("try_wait") {
            exited = Some(status);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let Some(status) = exited else {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "child ({driver:?}) did not terminate on signal {sig}; likely inherited SIG_IGN or blocked mask"
        );
    };
    assert_eq!(
        status.signal(),
        Some(sig),
        "child should terminate with signal {sig}, got {status:?}"
    );
}

#[test]
fn child_resets_ignored_signals_to_default() {
    let signals = [libc::SIGINT, libc::SIGQUIT, libc::SIGPROF];
    let _guard = SigActionGuard::ignore(&signals);
    for driver in test_drivers() {
        for sig in signals {
            assert_child_dies_from_signal(driver, sig);
        }
    }
    for sig in signals {
        // SAFETY: querying current disposition into a zeroed C POD struct.
        let mut cur: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(sig, std::ptr::null(), &mut cur) },
            0
        );
        assert_eq!(
            cur.sa_sigaction,
            libc::SIG_IGN,
            "spawning child mutated parent disposition for signal {sig}"
        );
    }
}

#[test]
fn child_unblocks_blocked_signals() {
    let signals = [libc::SIGINT, libc::SIGQUIT];
    let _guard = SigMaskGuard::block(&signals);
    for driver in test_drivers() {
        for sig in signals {
            assert_child_dies_from_signal(driver, sig);
        }
    }
    let mut cur = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: querying current thread signal mask into valid `sigset_t`.
    let cur = unsafe {
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), cur.as_mut_ptr()),
            0
        );
        cur.assume_init()
    };
    for sig in signals {
        // SAFETY: `cur` was initialized by `pthread_sigmask`.
        assert_eq!(
            unsafe { libc::sigismember(&cur, sig) },
            1,
            "spawning child mutated parent signal mask for signal {sig}"
        );
    }
}
