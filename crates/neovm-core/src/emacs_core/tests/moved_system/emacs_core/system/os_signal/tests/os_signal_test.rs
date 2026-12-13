//! Ledger 184: the OS signal dispositions this port never installed.
//!
//! GNU's `init_signals` (src/sysdep.c) ends with
//!
//! ```c
//!   #if !defined HAVE_ANDROID
//!   #ifdef SIGUSR1
//!     add_user_signal (SIGUSR1, "sigusr1");
//!   #endif
//!   #ifdef SIGUSR2
//!     add_user_signal (SIGUSR2, "sigusr2");
//!   #endif
//!   #endif
//! ```
//!
//! and `add_user_signal` (src/keyboard.c:8464-8483) ends with
//! `emacs_sigaction_init (&action, deliver_user_signal); sigaction (sig,
//! &action, 0);`.  Without that install the kernel's default disposition for
//! both signals is `Term`, so the editor DIES.  Measured, `-Q --batch`,
//! `kill -USR1` / `kill -USR2` at a process spinning in pure Lisp:
//!
//! ```text
//!              GNU 31.0.90                    this port, before
//!   SIGUSR2    rc=0, debug-on-quit t          rc=140, killed
//!   SIGUSR1    rc=0, nothing armed            rc=138, killed
//! ```

#[cfg(windows)]
use neovm_system::emacs_core::os_signal::{self as os_signal, HandledSignal};
#[cfg(unix)]
use neovm_system::emacs_core::os_signal::{
    self as os_signal, HandledSignal, InstalledDisposition, PreviousDisposition, UserSignalAction,
};

/// Send SIG to this whole process, the way `kill -USR1 PID` does.
///
/// `libc::raise` targets the calling THREAD, which is a weaker question than
/// the one GNU answers: `deliver_process_signal` (src/sysdep.c:1729-1751)
/// exists precisely because "POSIX says any thread can receive a signal that
/// is associated with a process".
#[cfg(unix)]
fn kill_self(sig: libc::c_int) {
    // SAFETY: `kill` with the caller's own pid and a valid signal number.
    let rc = unsafe { libc::kill(libc::getpid(), sig) };
    assert_eq!(rc, 0, "kill(getpid(), {sig}) failed");
}

/// `kill -SIG PID`, then WAIT until the delivery has been recorded.
///
/// **The wait is the design's claim under test, not a workaround.**  `strace`
/// of this very test shows the `kill` issued from libtest's worker thread and
/// the signal delivered to the MAIN thread:
///
/// ```text
///   3682381 kill(3682377, SIGUSR1)  = 0
///   3682377 --- SIGUSR1 {si_signo=SIGUSR1, si_code=SI_USER, si_pid=3682377} ---
/// ```
///
/// POSIX promises delivery before `kill` returns only when the signal goes to
/// the CALLING thread, and here the kernel chose otherwise -- which is exactly
/// the case `deliver_process_signal` (src/sysdep.c:1729-1751) exists for in
/// GNU and that this port handles by making the handler correct on any thread.
/// `raise`/`pthread_kill` would take the wait away and the question with it.
///
/// **What it waits FOR depends on the disposition, and ledger 200 measured why
/// that matters.**  GNU's user-signal handler ends with TWO stores --
/// `p->npending++; pending_signals = true;` (src/keyboard.c:8511-8512) -- and
/// this port's handler mirrors them; `handle_child_signal` makes NEITHER, and
/// its wake is `child_signal_notify` instead (src/process.c:7766-7767).  So:
///
/// * waiting only for the counter is ledger 199's ~50% flake: the handler's
///   FIRST store moves the counter, the caller returns between the two, and
///   the caller's next line reads what the SECOND store writes;
/// * waiting for `pending_signals` as well is right for a user signal and
///   **cannot ever be satisfied for SIGCHLD**, which never sets it -- measured
///   before this fix: every `kill_self_and_wait (Sigchld)` spun its whole 10s
///   deadline, and the pin that calls it took **10.039s**.
#[cfg(unix)]
fn kill_self_and_wait(signal: HandledSignal) {
    // Which stores this delivery is going to make, read off the disposition
    // rather than assumed, so a new disposition cannot silently inherit the
    // wrong wait.
    let sets_pending_signals = matches!(
        signal.disposition(),
        InstalledDisposition::UserSignal { .. }
    );
    let before = os_signal::pending_count(signal);
    kill_self(signal.number());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while (os_signal::pending_count(signal) == before
        || (sets_pending_signals && !os_signal::pending()))
        && std::time::Instant::now() < deadline
    {
        std::thread::yield_now();
    }
}

/// Fatal signals are captured without calling Lisp in the handler, then run
/// the ordinary kill-emacs boundary even under inhibit-quit. Later deliveries
/// cannot recursively run exit hooks while shutdown is in progress.
#[test]
#[cfg(unix)]
fn termination_capture_runs_kill_emacs_at_safe_point_once() {
    os_signal::install_termination(false);
    for sig in [libc::SIGTERM, libc::SIGHUP] {
        let mut eval = crate::emacs_core::eval_hook_installers::new_context();
        eval.eval_str("(setq signal-hook-count 0 inhibit-quit t kill-emacs-hook (list (lambda () (setq signal-hook-count (1+ signal-hook-count)))))").unwrap();
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(0, std::sync::atomic::Ordering::Release);
        let _ = os_signal::take_pending();
        kill_self(sig);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .load(std::sync::atomic::Ordering::Acquire)
            == 0
            || !os_signal::pending()
        {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(eval.shutdown_request().is_none(), "handler entered Lisp");
        assert!(
            eval.maybe_quit(&neovm_eval::emacs_core::eval::RootedScope::current())
                .and_then(neovm_eval::emacs_core::eval::QuitOutcome::into_result)
                .err()
                .is_some_and(|flow| flow.is_shutdown())
        );
        assert_eq!(eval.shutdown_request().unwrap().exit_code, sig);
        assert_eq!(
            eval.obarray().symbol_value_copied("signal-hook-count"),
            Some(neovm_value::value::Value::fixnum(1))
        );
        // Synchronous handler invocation avoids a later cross-thread delivery
        // escaping this test's process-global reset into another case.
        neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(sig);
        assert_eq!(os_signal::take_termination_signal(), None);
        assert_eq!(
            eval.obarray().symbol_value_copied("signal-hook-count"),
            Some(neovm_value::value::Value::fixnum(1))
        );
    }
    neovm_system::emacs_core::os_signal::test_support::termination_signal()
        .store(0, std::sync::atomic::Ordering::Release);
    let _ = os_signal::take_pending();
}

/// SIGINT is in GNU's fatal set too: `maybe_fatal_sig` captures SIGHUP,
/// **SIGINT** and SIGTERM alike (`src/sysdep.c:2044-2046`), so `kill -INT`
/// runs the ordinary kill-emacs boundary (hooks, exit code = the signal)
/// instead of dropping the daemon without them.
///
/// The disposition is asserted *before* the self-kill: without a handler this
/// test process would simply die by SIGINT, which nextest reports as a killed
/// test rather than a failed assertion.
#[test]
#[cfg(unix)]
fn sigint_is_captured_like_the_other_fatal_signals() {
    os_signal::install_termination(false);
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: initialized storage for a valid signal number.
    assert_eq!(
        unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut action) },
        0
    );
    assert_eq!(
        action.sa_sigaction,
        neovm_system::emacs_core::os_signal::test_support::deliver_user_signal_addr(),
        "SIGINT must be captured before this test signals itself"
    );

    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        "(setq sigint-hook-count 0 kill-emacs-hook (list (lambda () (setq sigint-hook-count (1+ sigint-hook-count)))))",
    )
    .unwrap();
    neovm_system::emacs_core::os_signal::test_support::termination_signal()
        .store(0, std::sync::atomic::Ordering::Release);
    let _ = os_signal::take_pending();
    kill_self(libc::SIGINT);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while neovm_system::emacs_core::os_signal::test_support::termination_signal()
        .load(std::sync::atomic::Ordering::Acquire)
        == 0
        || !os_signal::pending()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "SIGINT was never captured"
        );
        std::thread::yield_now();
    }
    assert!(eval.shutdown_request().is_none(), "handler entered Lisp");
    assert!(
        eval.maybe_quit(&neovm_eval::emacs_core::eval::RootedScope::current())
            .and_then(neovm_eval::emacs_core::eval::QuitOutcome::into_result)
            .err()
            .is_some_and(|flow| flow.is_shutdown())
    );
    assert_eq!(eval.shutdown_request().unwrap().exit_code, libc::SIGINT);
    assert_eq!(
        eval.obarray().symbol_value_copied("sigint-hook-count"),
        Some(neovm_value::value::Value::fixnum(1))
    );
    neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(libc::SIGINT);
    assert_eq!(os_signal::take_termination_signal(), None);
    neovm_system::emacs_core::os_signal::test_support::termination_signal()
        .store(0, std::sync::atomic::Ordering::Release);
    let _ = os_signal::take_pending();
}

/// SIGTERM arriving mid-match must abort the regex backtracker immediately
/// (even under `(let ((inhibit-quit t)) ...)`), unwind to `maybe_quit()`, and
/// trigger orderly `kill-emacs` with exit code `SIGTERM` (15).
#[test]
#[cfg(unix)]
fn sigterm_aborts_pathological_regex_and_runs_kill_emacs_even_with_inhibit_quit() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    for (label, form) in [
        (
            "string-match",
            r#"(let ((inhibit-quit t)) (string-match "\\(\\(?:a\\|a\\)*\\)\\1x" (make-string 60 ?a)))"#,
        ),
        (
            "re-search-forward",
            r#"(progn (erase-buffer) (insert (make-string 60 ?a)) (goto-char (point-min)) (let ((inhibit-quit t)) (re-search-forward "\\(\\(?:a\\|a\\)*\\)\\1x" nil t)))"#,
        ),
    ] {
        let mut eval = crate::emacs_core::eval_hook_installers::new_context();
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(0, Ordering::Release);
        let _ = os_signal::take_pending();

        let done = Arc::new(AtomicBool::new(false));
        let done_bg = Arc::clone(&done);
        let bg = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            if !done_bg.load(Ordering::Acquire) {
                neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(
                    libc::SIGTERM,
                );
            }
        });

        let res = eval.eval_str(form);
        done.store(true, Ordering::Release);
        bg.join().expect("background SIGTERM thread");

        assert!(
            matches!(res, Err(neovm_value::error::EvalError::Shutdown(ref req)) if req.exit_code == libc::SIGTERM),
            "{label}: SIGTERM must abort pathological regex into Shutdown(SIGTERM), got {res:?}"
        );
        assert_eq!(
            eval.shutdown_request().map(|r| r.exit_code),
            Some(libc::SIGTERM),
            "{label}: shutdown exit code must equal SIGTERM"
        );
    }

    neovm_system::emacs_core::os_signal::test_support::termination_signal()
        .store(0, Ordering::Release);
    let _ = os_signal::take_pending();
}

/// Non-fatal user signals (`SIGUSR1`) arriving mid-match must:
/// 1. Break out of a pathological regex into `quit`/debugger when
///    `debug-on-event` names `'sigusr1`, and
/// 2. Drain and retry cleanly (never returning a false `nil`!) when
///    `debug-on-event` is `nil`.
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn sigusr1_during_regex_honors_debug_on_event_and_retries_benign_delivery() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // 1. debug-on-event = 'sigusr1 aborts pathological string-match with quit.
    {
        let mut eval = crate::emacs_core::eval_hook_installers::new_context();
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(0, Ordering::Release);
        let _ = os_signal::take_pending();
        eval.eval_str(
            "(progn (setq debug-on-event 'sigusr1 debugger (lambda (&rest _) (throw 'entered-debugger 'ok))) (fset 'debug-early (lambda (&rest _) (throw 'entered-debugger 'ok))))",
        )
        .unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let done_bg = Arc::clone(&done);
        let bg = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            if !done_bg.load(Ordering::Acquire) {
                neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(
                    libc::SIGUSR1,
                );
            }
        });

        let res = eval.eval_str(
            r#"(catch 'entered-debugger (string-match "\\(\\(?:a\\|a\\)*\\)\\1x" (make-string 60 ?a)))"#,
        );
        done.store(true, Ordering::Release);
        bg.join().expect("background SIGUSR1 thread");

        assert_eq!(
            res.expect("SIGUSR1 with debug-on-event='sigusr1 must abort regex into debugger"),
            neovm_value::value::Value::symbol("ok"),
        );
        let _ = os_signal::take_pending();
    }

    // 2. Benign SIGUSR1 (debug-on-event = nil) must drain and retry, returning
    //    the true match rather than a false nil.
    {
        let mut eval = crate::emacs_core::eval_hook_installers::new_context();
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(0, Ordering::Release);
        let _ = os_signal::take_pending();
        eval.eval_str("(setq debug-on-event nil)").unwrap();
        neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(libc::SIGUSR1);
        let res = eval
            .eval_str(r#"(string-match "needle" "haystack needle haystack")"#)
            .expect("benign SIGUSR1 must not fail string-match");
        assert_eq!(res, neovm_value::value::Value::fixnum(9));
        let _ = os_signal::take_pending();
    }
}

/// B1: An aborted regex search must NEVER return a bogus `nil` when
/// `maybe_quit()` returns `Ok(())`:
/// 1. Stale `TerminationSignal` bit with `TERMINATION_SIGNAL == -1` (e.g.
///    first regex inside `kill-emacs-hook` or after Main won the latch race).
/// 2. `shutdown_request.is_some()` when `TerminationSignal` is raised (latch
///    is taken and dropped because shutdown is already recorded).
#[test]
#[cfg(unix)]
fn stale_termination_bit_and_kill_emacs_hook_regex_never_return_false_nil() {
    use neovm_eval::emacs_core::eval::{ASYNC_ATTENTION, AsyncSource};
    use neovm_value::value::Value;
    use std::sync::atomic::Ordering;

    // Case 1: stale TerminationSignal bit while latch is already -1.
    // Call the search builtins directly so outer `eval_str` `maybe_quit()`
    // does not clear the bit before entering the matcher.
    {
        let mut eval = crate::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            r#"(progn (erase-buffer) (insert "haystack needle") (goto-char (point-min)))"#,
        )
        .unwrap();
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(-1, Ordering::Release);
        ASYNC_ATTENTION.raise(AsyncSource::TerminationSignal);

        let sm = neovm_eval::emacs_core::builtins::search::builtin_string_match_slice(
            &mut eval,
            &[Value::string("needle"), Value::string("haystack needle")],
        )
        .expect("stale TerminationSignal bit must not fail string-match");
        assert_eq!(
            sm,
            Value::fixnum(9),
            "B1: stale TerminationSignal bit must return true match 9, not nil"
        );

        // Re-raise stale bit and verify re-search-forward (without NOERROR)
        // never returns nil either.
        ASYNC_ATTENTION.raise(AsyncSource::TerminationSignal);
        let rs = neovm_eval::emacs_core::builtins::search::builtin_re_search_forward_4(
            &mut eval,
            Value::string("needle"),
            Value::NIL,
            Value::NIL,
            Value::NIL,
        )
        .expect("stale TerminationSignal bit must not fail re-search-forward");
        assert_eq!(
            rs,
            Value::fixnum(16),
            "B1: stale TerminationSignal bit must return true buffer match 16, not nil"
        );
    }

    // Case 2: `shutdown_request.is_some()` when a new TerminationSignal arrives
    // (latch is taken and dropped by `maybe_quit()` returning `Ok(())`).
    {
        let mut eval = crate::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            r#"(progn (erase-buffer) (insert "haystack needle") (goto-char (point-min)))"#,
        )
        .unwrap();
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(0, Ordering::Release);
        let _ = os_signal::take_pending();
        // Enter shutdown so `eval.shutdown_request()` becomes `Some(...)`.
        neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(libc::SIGTERM);
        assert!(
            eval.maybe_quit(&neovm_eval::emacs_core::eval::RootedScope::current())
                .and_then(neovm_eval::emacs_core::eval::QuitOutcome::into_result)
                .err()
                .is_some_and(|f| f.is_shutdown())
        );
        assert!(eval.shutdown_request().is_some());

        // Now deliver a fresh termination signal while `shutdown_request` is
        // already `Some(...)`: `maybe_quit()` takes the latch and returns Ok(()),
        // so the direct regex search MUST retry and return the real match.
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(0, Ordering::Release);
        neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(libc::SIGTERM);
        let rs = neovm_eval::emacs_core::builtins::search::builtin_re_search_forward_4(
            &mut eval,
            Value::string("needle"),
            Value::NIL,
            Value::NIL,
            Value::NIL,
        )
        .expect("shutdown_request present must not fail re-search-forward");
        assert_eq!(
            rs,
            Value::fixnum(16),
            "B1: shutdown_request present must return true buffer match 16, not nil"
        );
    }

    neovm_system::emacs_core::os_signal::test_support::termination_signal()
        .store(0, Ordering::Release);
    let _ = os_signal::take_pending();
}

/// M2 + #20882 Item 6 (deterministic): benign SIGUSR1 delivered before AND
/// during a regex search must drain in place with ZERO search restarts
/// (`regex_retry_attempts_for_test()` delta == 0) while preserving `PENDING`
/// for `read_char`.
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn rapid_benign_sigusr1_during_regex_completes_without_livelock() {
    use neovm_value::value::Value;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    neovm_system::emacs_core::os_signal::test_support::termination_signal()
        .store(0, Ordering::Release);
    let _ = os_signal::take_pending();
    eval.eval_str("(setq debug-on-event nil throw-on-input nil)")
        .unwrap();

    // 1. Deterministic pre-delivered benign SIGUSR1 before direct builtin entry:
    //    before M2 fix this aborted and restarted (retry delta == 1); after M2
    //    fix `poll_os_signal_for_leaf` drains `OsSignal` in place (delta == 0).
    neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(libc::SIGUSR1);
    let retries_before_single =
        neovm_eval::emacs_core::builtins::search::regex_retry_attempts_for_test();
    let single_res = neovm_eval::emacs_core::builtins::search::builtin_string_match_slice(
        &mut eval,
        &[Value::string("needle"), Value::string("haystack needle")],
    )
    .expect("pre-delivered benign SIGUSR1 must not fail string-match");
    let retries_single = neovm_eval::emacs_core::builtins::search::regex_retry_attempts_for_test()
        - retries_before_single;
    assert_eq!(single_res, Value::fixnum(9));
    assert_eq!(
        retries_single, 0,
        "M2: pre-delivered benign SIGUSR1 must drain in place with 0 retries"
    );
    assert_eq!(
        os_signal::pending_count(HandledSignal::Sigusr1),
        1,
        "M2: benign SIGUSR1 delivery must remain queued in PENDING for read_char"
    );
    let _ = os_signal::take_pending();

    // 2. Deterministic multi-delivery benign SIGUSR1 burst during a backtracking
    //    search: ZERO restarts (`retries == 0`) regardless of CPU speed.
    let done = Arc::new(AtomicBool::new(false));
    let sent = Arc::new(AtomicUsize::new(0));
    let done_bg = Arc::clone(&done);
    let sent_bg = Arc::clone(&sent);
    let retries_before_burst =
        neovm_eval::emacs_core::builtins::search::regex_retry_attempts_for_test();
    let bg = std::thread::spawn(move || {
        while !done_bg.load(Ordering::Acquire) && sent_bg.load(Ordering::Relaxed) < 64 {
            neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(libc::SIGUSR1);
            sent_bg.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    });
    let res = neovm_eval::emacs_core::builtins::search::builtin_string_match_slice(
        &mut eval,
        &[
            Value::string(r"\(\(?:a\|a\)*\)\1x"),
            Value::string(&"a".repeat(16)),
        ],
    )
    .expect("benign SIGUSR1 burst must not fail string-match");
    done.store(true, Ordering::Release);
    bg.join().expect("background SIGUSR1 burst thread");

    let retries_burst = neovm_eval::emacs_core::builtins::search::regex_retry_attempts_for_test()
        - retries_before_burst;
    assert_eq!(res, Value::NIL);
    assert_eq!(
        retries_burst,
        0,
        "M2: benign SIGUSR1 burst must never restart the regex search (sent={})",
        sent.load(Ordering::Relaxed),
    );
    let _ = os_signal::take_pending();
}

/// #20882 Items 3 & 4:
/// 1. Non-retryable matcher (`RegexQuitControl::default()`) under a pending
///    `AbortForPendingSignal` (`SIGUSR2` matching `debug-on-event`) must latch
///    on the first poll (`leaf_os_signal_poll_calls` delta == 1) rather than
///    re-entering `poll_os_signal_for_leaf` on every poll of the match.
/// 2. Non-retryable `FastStringMatchSyntax::search` must NEVER return a bogus
///    no-match when `SIGTERM` arrives after `shutdown_request` is already
///    published or when a stale `TerminationSignal` bit is set.
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn non_retryable_regex_latches_pending_signal_and_survives_post_shutdown_sigterm() {
    use neovm_eval::emacs_core::builtins::search::FastStringMatchSyntax;
    use neovm_eval::emacs_core::eval::{ASYNC_ATTENTION, AsyncSource};
    use neovm_value::value::Value;
    use std::sync::atomic::Ordering;

    // 1. Item 3: non-retryable matcher latches `AbortForPendingSignal` after 1 poll.
    {
        let mut eval = crate::emacs_core::eval_hook_installers::new_context();
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(0, Ordering::Release);
        let _ = os_signal::take_pending();
        eval.eval_str("(setq debug-on-event 'sigusr2)").unwrap();
        neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(libc::SIGUSR2);

        let pat_val = Value::string(r"\(\(?:a\|a\)*\)\1x");
        let text_val = Value::string(&"a".repeat(14));
        let syntax = FastStringMatchSyntax::for_current_buffer(&eval);
        let calls_before =
            neovm_system::emacs_core::os_signal::test_support::leaf_os_signal_poll_calls();
        let res = syntax
            .search(
                eval.variables(),
                eval.buffer_manager(),
                pat_val.as_lisp_string().unwrap(),
                text_val.as_lisp_string().unwrap(),
                neovm_text::emacs_core::regex::SearchedString::Heap(text_val),
                0,
                false,
            )
            .expect("non-retryable search must complete");
        let calls_delta =
            neovm_system::emacs_core::os_signal::test_support::leaf_os_signal_poll_calls()
                - calls_before;
        assert!(res.is_none());
        assert_eq!(
            calls_delta, 1,
            "Item 3: non-retryable leaf must latch AbortForPendingSignal after 1 cold poll, got {calls_delta}"
        );
        let _ = os_signal::take_pending();
    }

    // 2. Item 4: non-retryable `FastStringMatchSyntax::search` never returns bogus
    //    None on `SIGTERM` after `shutdown_request.is_some()` or stale bit.
    {
        let mut eval = crate::emacs_core::eval_hook_installers::new_context();
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(0, Ordering::Release);
        let _ = os_signal::take_pending();
        // Publish `shutdown_request = Some(...)`.
        neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(libc::SIGTERM);
        assert!(
            eval.maybe_quit(&neovm_eval::emacs_core::eval::RootedScope::current())
                .and_then(neovm_eval::emacs_core::eval::QuitOutcome::into_result)
                .err()
                .is_some_and(|f| f.is_shutdown())
        );
        assert!(eval.shutdown_request().is_some());

        // Deliver a fresh SIGTERM while `shutdown_request` is already `Some(...)`.
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(0, Ordering::Release);
        neovm_system::emacs_core::os_signal::test_support::deliver_user_signal(libc::SIGTERM);

        let pat_val = Value::string("needle");
        let text_val = Value::string("haystack needle");
        let syntax = FastStringMatchSyntax::for_current_buffer(&eval);
        let hit = syntax
            .search(
                eval.variables(),
                eval.buffer_manager(),
                pat_val.as_lisp_string().unwrap(),
                text_val.as_lisp_string().unwrap(),
                neovm_text::emacs_core::regex::SearchedString::Heap(text_val),
                0,
                false,
            )
            .expect("non-retryable FastStringMatchSyntax::search must not error");
        assert!(
            hit.is_some(),
            "Item 4: non-retryable regex under post-shutdown SIGTERM must return match, not bogus None"
        );

        // Stale TerminationSignal bit while latch == -1 must also return true match.
        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(-1, Ordering::Release);
        ASYNC_ATTENTION.raise(AsyncSource::TerminationSignal);
        let hit2 = syntax
            .search(
                eval.variables(),
                eval.buffer_manager(),
                pat_val.as_lisp_string().unwrap(),
                text_val.as_lisp_string().unwrap(),
                neovm_text::emacs_core::regex::SearchedString::Heap(text_val),
                0,
                false,
            )
            .expect("stale TerminationSignal bit must not error");
        assert!(
            hit2.is_some(),
            "Item 4: stale TerminationSignal bit must not cause bogus None on non-retryable regex"
        );

        neovm_system::emacs_core::os_signal::test_support::termination_signal()
            .store(0, Ordering::Release);
        let _ = os_signal::take_pending();
    }
}

/// The red this entry started from: with no handler installed, this test's
/// process is TERMINATED by the signal and nextest reports it killed rather
/// than failed.  It survives only because [`os_signal::install`] ran.
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn a_user_signal_does_not_terminate_this_process_like_gnu() {
    let report = os_signal::install();
    assert!(
        report.installed_count() > 0,
        "install() reported no dispositions: {report:?}"
    );

    kill_self_and_wait(HandledSignal::Sigusr1);
    kill_self_and_wait(HandledSignal::Sigusr2);

    // Reaching this line at all is the assertion GNU's `rc=0` column makes.
    let pending = os_signal::take_pending();
    assert_eq!(
        pending[HandledSignal::Sigusr1 as usize],
        1,
        "SIGUSR1 was survived but not recorded: {pending:?}"
    );
    assert_eq!(
        pending[HandledSignal::Sigusr2 as usize],
        1,
        "SIGUSR2 was survived but not recorded: {pending:?}"
    );
}

/// GNU installs these two and nothing else wanted them: the previous
/// disposition of both is `SIG_DFL`.
///
/// This is the control on the install itself.  GNU works around exactly one
/// library that claims a signal it also wants (`lib_child_handler`,
/// src/process.c:7654-7660, for Glib's SIGCHLD); there is no such library for
/// SIGUSR1/2 on this platform, and GNU's own reason for skipping them --
/// `#if !defined HAVE_ANDROID`, because `android_select` uses them -- does not
/// apply here.
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn the_two_user_signals_were_unclaimed_before_this_port_installed_them() {
    let report = os_signal::install();
    for signal in [HandledSignal::Sigusr1, HandledSignal::Sigusr2] {
        assert_eq!(
            report.previous(signal),
            PreviousDisposition::Default,
            "{signal:?} was already claimed by something else"
        );
    }
}

/// Every handled signal names its GNU install site, its Lisp name and its
/// disposition, and the table cannot be emptied.
///
/// The shape is ledger 177's `post_image_init.rs` and ledger 180's
/// `child_status.rs`: `ALL` is declared with length `COUNT`, derived from the
/// last discriminant, so a variant that is not listed is a compile error, and
/// an emptied table fails here rather than passing over nothing.
#[test]
#[cfg(unix)]
fn every_handled_signal_carries_its_gnu_citation_and_disposition() {
    assert_eq!(
        HandledSignal::COUNT,
        2,
        "GNU installs a user-signal handler for exactly SIGUSR1 and SIGUSR2 \
         (src/sysdep.c, init_signals); a third needs its own citation.  \
         SIGCHLD is NOT one: ledger 208 deleted the trigger after measuring \
         that its record is the walk's (which cannot run in a handler here) \
         and its wake never existed"
    );
    assert_eq!(HandledSignal::ALL.len(), HandledSignal::COUNT);

    for signal in HandledSignal::ALL {
        assert!(
            signal.gnu().starts_with("src/"),
            "{signal:?} has no GNU citation"
        );
        assert!(signal.number() > 0, "{signal:?} has no signal number");
        // Exhaustive on purpose: a disposition added without an arm here is a
        // compile error rather than a silently unclassified signal.
        match signal.disposition() {
            InstalledDisposition::UserSignal { lisp_name } => assert!(
                !lisp_name.is_empty(),
                "{signal:?} has no `add_user_signal' NAME"
            ),
        }
    }

    assert_eq!(HandledSignal::Sigusr1.number(), libc::SIGUSR1);
    assert_eq!(HandledSignal::Sigusr2.number(), libc::SIGUSR2);
    assert_eq!(
        HandledSignal::Sigusr1.disposition(),
        InstalledDisposition::UserSignal {
            lisp_name: "sigusr1"
        }
    );
    assert_eq!(
        HandledSignal::Sigusr2.disposition(),
        InstalledDisposition::UserSignal {
            lisp_name: "sigusr2"
        }
    );
}

/// GNU leaves the two user signals to `android_select` in
/// `src/sysdep.c:init_signals`, and ledger 208 took SIGCHLD out of this
/// module's set entirely, so Android installs nothing.
#[test]
#[cfg(target_os = "android")]
fn android_advertises_only_the_signal_gnu_permits_the_editor_to_own() {
    assert!(os_signal::supported_signals().is_empty());
}

#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn posix_hosts_advertise_the_complete_logical_signal_set() {
    assert_eq!(os_signal::supported_signals(), &HandledSignal::ALL);
}

/// GNU's `handle_user_signal` decides between two arms by comparing
/// `Vdebug_on_event`'s symbol name with the signal's `add_user_signal` name
/// (src/keyboard.c:8487-8508).  Here that comparison runs on the Lisp thread
/// at the safe point, because BOTH arms touch Lisp state.
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn debug_on_event_selects_the_debugger_arm_by_name_like_gnu() {
    // `debug-on-event' defaults to `sigusr2' (src/keyboard.c:14358-14367).
    assert_eq!(
        UserSignalAction::for_signal(HandledSignal::Sigusr2, Some("sigusr2")),
        UserSignalAction::EnterDebugger
    );
    assert_eq!(
        UserSignalAction::for_signal(HandledSignal::Sigusr1, Some("sigusr2")),
        UserSignalAction::QueueEvent {
            lisp_name: "sigusr1"
        }
    );
    // `if (SYMBOLP (Vdebug_on_event))' (:8492): a non-symbol selects no arm.
    assert_eq!(
        UserSignalAction::for_signal(HandledSignal::Sigusr2, None),
        UserSignalAction::QueueEvent {
            lisp_name: "sigusr2"
        }
    );
}

/// **Why rows 2 and 3 of ledger 184 are declined**, measured rather than
/// argued.
///
/// `(process-attributes pid)` answers `"Z"` here and `nil` in GNU, and
/// `(signal-process p 0)` answers `0` here and `-1` in GNU, because GNU's
/// SIGCHLD handler REAPS: `child_status_changed` is `waitpid`
/// (src/process.c:7741-7742), so GNU's exited child is gone from the OS within
/// microseconds and this port's is a zombie until something waits.
///
/// Both rows therefore need a reaper that runs with nobody waiting -- ledger
/// 180 §9.1's "dedicated reaper" -- and its cost is not the thread:
///
/// > `waitpid` must then have exactly ONE owner, and today every
/// > `try_wait`/`poll_child_status` path reaps on the Lisp thread, so a second
/// > reaper is a double-reap hazard across the whole file.
///
/// This is that hazard as a measurement.  `std::process::Child` owns its
/// child's reap; a second reaper that gets there first takes the status the
/// owner would have reported, and the owner is left with `ECHILD` and no exit
/// code -- which is exactly the `(exit . 7)` this port's `process-status`
/// answers from.  Five call sites reach a reap today (`process.rs:975`,
/// `:984`, `:6340`, `:6359`, and `sys::poll_child_status`), three of them
/// through `std::process::Child`.
#[test]
#[cfg(unix)]
fn a_second_reaper_takes_the_exit_status_the_owner_would_have_reported() {
    let mut child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("exit 7")
        .spawn()
        .expect("spawn /bin/sh");
    let pid = child.id() as libc::pid_t;

    // The reaper GNU's SIGCHLD handler is, arriving first.
    let mut raw: libc::c_int = 0;
    // SAFETY: a blocking `waitpid` on a child of this process.
    let reaped = unsafe { libc::waitpid(pid, &mut raw, 0) };
    assert_eq!(reaped, pid, "the second reaper did not get the child");
    assert!(libc::WIFEXITED(raw));
    assert_eq!(
        libc::WEXITSTATUS(raw),
        7,
        "the second reaper holds the exit code"
    );

    // And the owner can no longer report it.  This is the whole reason rows 2
    // and 3 are their own entry: closing them means giving `waitpid` ONE owner
    // across every site above, not adding a thread.
    let owner_says = child.try_wait();
    assert!(
        !matches!(owner_says, Ok(Some(_))),
        "the owning std::process::Child still reported a status ({owner_says:?}); \
         if that ever becomes true the double-reap hazard is gone and ledger \
         184's rows 2 and 3 can be reconsidered"
    );
}

/// The handler's wake is GNU's, and the fd it needs exists.
///
/// GNU's `child_signal_init` (src/process.c:7580-7597) makes a nonblocking
/// pipe, `add_read_fd`s the read end, and `child_signal_notify` writes one
/// byte to the write end from signal context -- the ONE thing left in GNU's
/// handler after `emacs_perror` had to be deleted for reaching `malloc`
/// through `strerror_l` (:7630-7649).
///
/// This asserts the mechanism rather than the wiring, and the difference is
/// ledger 184's declared residual: the read end is created and the byte is
/// written, but the fd is **not yet registered with the wait poller**.
///
/// **So the byte wakes nobody, and ledger 200 measured that rather than
/// assuming it.**  An earlier version of this docstring said a delivery during
/// a block is "noticed through `epoll_wait`'s EINTR (which signal(7) says is
/// never restarted)"; that is true of the syscall and false of this port's
/// call site, because `polling::Poller::wait` catches `ErrorKind::Interrupted`
/// and re-enters the wait itself (polling-3.11.0/src/lib.rs:751-764).
/// Measured: a confirmed SIGCHLD delivered 200ms into a 3s block left it
/// running the full 3.000038747s, while a real child's `pidfd` returned the
/// same block at once.  Registering this fd is what would make the byte a wake
/// (GNU `add_read_fd`s it in `child_signal_init`, src/process.c:7590-7595, and
/// clears it by hand at :5537-5543 so the notify is not starved by its own
/// wake) -- and ledger 200 §9 is the measurement of what that would then be
/// worth, which on a `pidfd` backend is nothing.
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn the_handler_has_gnus_self_pipe_and_it_carries_a_byte() {
    let report = os_signal::install();
    let read_fd = report
        .self_pipe_read_fd()
        .expect("install created GNU's self-pipe");

    // Drain anything an earlier test in this process left behind.
    let mut sink = [0u8; 64];
    loop {
        // SAFETY: a nonblocking read of the pipe's own read end.
        let n = unsafe { libc::read(read_fd, sink.as_mut_ptr().cast(), sink.len()) };
        if n <= 0 {
            break;
        }
    }

    kill_self_and_wait(HandledSignal::Sigusr1);
    let _ = os_signal::take_pending();

    // The read RETRIES, and that is not tidiness: `kill_self_and_wait`
    // returns as soon as the counter moves, and the counter bump is the
    // handler's FIRST operation -- GNU's own order, `p->npending++;
    // pending_signals = true;` and only then the notify (src/keyboard.c:
    // 8511-8512, src/process.c:7766-7767).  The handler may be running on
    // another thread, which is the property this whole module is built
    // around, so between the bump and the `write` there is a real window.
    // Reading once caught this suite with EAGAIN.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let (mut n, mut errno);
    loop {
        // SAFETY: as above.
        n = unsafe { libc::read(read_fd, sink.as_mut_ptr().cast(), sink.len()) };
        errno = std::io::Error::last_os_error();
        if n >= 1 || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::yield_now();
    }
    assert!(
        n >= 1,
        "the handler wrote no wake byte to the self-pipe \
         (read fd {read_fd} returned {n}, errno {errno:?})"
    );
}

/// GNU creates both pipe ends close-on-exec and nonblocking.  Nonblocking on
/// the write end is a correctness property: a full pipe must coalesce wakes,
/// never suspend inside the async signal handler.
#[test]
#[cfg(unix)]
fn the_wake_pipe_has_gnus_descriptor_flags_on_both_ends() {
    let report = os_signal::install();
    let fds = report
        .self_pipe_fds()
        .expect("install created GNU's self-pipe");

    for fd in fds {
        // SAFETY: `fd` is an open descriptor owned by the process-lifetime
        // install report; F_GETFL/F_GETFD do not mutate it.
        let status_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        let descriptor_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert_ne!(status_flags, -1, "F_GETFL failed for wake fd {fd}");
        assert_ne!(descriptor_flags, -1, "F_GETFD failed for wake fd {fd}");
        assert_ne!(
            status_flags & libc::O_NONBLOCK,
            0,
            "wake fd {fd} can block in signal context"
        );
        assert_ne!(
            descriptor_flags & libc::FD_CLOEXEC,
            0,
            "wake fd {fd} leaks through exec"
        );
    }
}

/// GNU's forwarding handler saves and restores errno so an asynchronous
/// delivery cannot corrupt the interrupted operation's failure state
/// (src/sysdep.c:1733-1750).  Using `raise` here deliberately exercises the
/// handler on this thread so the before/after errno slot is the same one.
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn the_handler_preserves_errno_like_gnu() {
    let _ = os_signal::install();
    let expected = errno::Errno(libc::EBUSY);
    errno::set_errno(expected);

    // SAFETY: SIGUSR1 is installed by the call above and `raise` targets this
    // thread synchronously.
    let rc = unsafe { libc::raise(HandledSignal::Sigusr1.number()) };
    assert_eq!(rc, 0, "raise(SIGUSR1) failed");
    assert_eq!(errno::errno(), expected);
    let _ = os_signal::take_pending();
}

/// The counter the handler bumps must be lock-free, or the handler is not
/// async-signal-safe no matter what it is written in.
///
/// GNU's is a plain `int` (`p->npending`, src/keyboard.c:8456) reached only
/// from the thread `deliver_process_signal` forwarded to.  This port's
/// handler runs on whatever thread the kernel picked, so the counter has to
/// be an atomic -- and an atomic that fell back to a lock would put a lock in
/// signal context, which is exactly the state this module exists to exclude.
#[test]
#[cfg(unix)]
fn the_pending_counters_are_lock_free() {
    // `Atomic*::is_lock_free` is still unstable, and `target_has_atomic` is
    // the stable spelling of the same fact: rustc sets it only for widths the
    // target implements natively, and for any other width `core` would fall
    // back to a lock -- which is the state this refuses to build against. The
    // fact is fixed at compile time, so it is checked there: a runtime
    // `assert!` on it would be folded to a constant.
    #[cfg(not(target_has_atomic = "32"))]
    compile_error!(
        "AtomicU32 is not native on this target, so the pending-signal counter \
         would take a lock in signal context"
    );
    // The pending-signal flag is one bit of the evaluator's asynchronous-
    // attention word, raised with `AtomicU32::fetch_or`: the same width, so
    // the check above covers it too. Pin that the word stays that width.
    let _: fn(&std::sync::atomic::AtomicU32, u32, std::sync::atomic::Ordering) -> u32 =
        std::sync::atomic::AtomicU32::fetch_or;
    assert_eq!(
        std::mem::size_of_val(&neovm_eval::emacs_core::eval::ASYNC_ATTENTION.load()),
        4,
        "the asynchronous-attention word is an AtomicU32"
    );
}
// The trigger's ENGAGEMENT counter, and the previous disposition it replaced.

/// A delivered SIGCHLD does NOT reach `maybe_quit`, and the drain there says
/// so with a number.
///
/// GNU's two handlers end on two different flags, and the difference is this
/// entry's finding rather than trivia:
///
/// * `handle_user_signal` ends `p->npending++; pending_signals = true;`
///   (src/keyboard.c:8511-8512), and `pending_signals` is what `maybe_quit`
///   tests (src/lisp.h:3896-3900);
/// * `handle_child_signal` ends `if (changed) child_signal_notify ();`
///   (src/process.c:7766-7767), one `emacs_write` to a self-pipe -- and never
///   assigns `pending_signals`: `grep -n 'pending_signals = ' src/*.c` returns
///   eleven lines and **not one is in `process.c`**.
///
/// Ledger 193 wired SIGCHLD to `pending_signals` and drained it at
/// `maybe_quit`, where GNU's `process_pending_signals` notifies nothing at all
/// (`pending_signals = false; handle_async_input (); do_pending_atimers ();`,
/// src/keyboard.c:8367-8372, `grep -c status_notify` = 0).  Ledger 208 removed
/// the disposition entirely.  456ab01b28 re-added GNU's disposition as a
/// flag-only equivalent of `catch_child_signal` (src/process.c:8645-8662);
/// `os_signal::install` therefore claims SIGCHLD again.  The wire this pin
/// keeps cut is the `pending_signals` one: a real delivery may reach the
/// process latch, but it does not set `pending_signals` and does not make
/// `maybe_quit`'s drain do anything.
///
/// The delivery is a `kill` to the PROCESS, not `raise`, so the kernel may
/// pick any thread -- the property this module is built around.
#[cfg(unix)]
#[test]
fn a_delivered_sigchld_never_touches_pending_signals() {
    let report = os_signal::install();
    assert_eq!(
        report.installed_count(),
        os_signal::supported_signals().len(),
        "install() did not install every disposition: {report:?}"
    );

    // The evaluator is built BEFORE the delivery, and that ordering is a
    // measurement rather than tidiness: building an evaluator runs Lisp, and
    // Lisp reaches every safe point there is.
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();

    // Whatever an earlier test in this binary left behind, so the counts below
    // are this delivery's.
    let _ = os_signal::take_pending();

    // The control that the signal was really delivered, without a counter to
    // read: `install()` claims SIGCHLD with the flag-only equivalent of GNU's
    // `deliver_child_signal` (src/process.c:8645-8662), so a known, non-default
    // disposition is what `kill` below reaches.
    // SAFETY: `old` is written by `sigaction` before it is read; a null `act`
    // means "query only".
    let disposition = unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        assert_eq!(
            libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut old),
            0,
            "could not read SIGCHLD's disposition"
        );
        old.sa_sigaction
    };
    assert_ne!(
        disposition,
        libc::SIG_DFL,
        "SIGCHLD must keep GNU's `catch_child_signal` disposition \
         (src/process.c:8645-8662), the entry 456ab01b28 re-added after \
         ledger 208 removed it"
    );
    assert_ne!(
        disposition,
        libc::SIG_IGN,
        "GNU replaces SIG_IGN with a real child handler too \
         (src/process.c:8655-8659)"
    );
    kill_self(libc::SIGCHLD);

    assert!(
        !os_signal::pending(),
        "GNU's SIGCHLD handler never assigns `pending_signals' -- \
         `grep -n 'pending_signals = ' src/*.c` has no hit in process.c"
    );

    let drain = os_signal::drain_pending_os_signals(&mut eval).unwrap();
    assert_eq!(
        drain,
        Default::default(),
        "`process_pending_signals' did something for a signal nothing here \
         handles: {drain:?}"
    );
}

/// GNU's `pending_signals = true` is the evaluator's asynchronous-attention
/// bit here: a real delivery sends the next safe point to its slow path, and
/// the drain there lowers the bit again (`process_pending_signals` opens with
/// `pending_signals = false`, src/keyboard.c:8367-8372), so one delivery does
/// not make every later safe point take the cold path.
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn os_signal_bit_raised_by_handler_and_cleared_by_drain() {
    let report = os_signal::install();
    assert!(report.installed_count() > 0, "{report:?}");
    // Built before the delivery: building an evaluator runs Lisp, which
    // reaches every safe point (see the SIGCHLD pin above).
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let _ = os_signal::take_pending();
    assert!(!os_signal::pending());
    assert!(
        eval.maybe_quit_hot_ok(),
        "nothing pending before the delivery"
    );

    kill_self_and_wait(HandledSignal::Sigusr1);
    assert!(os_signal::pending(), "the handler raised the bit");
    assert!(
        !eval.maybe_quit_hot_ok(),
        "a pending signal is due at the next safe point"
    );
    // `debug-on-event` defaults to `sigusr2`, so SIGUSR1 takes the queue arm:
    // no quit, the delivery stays counted for the input path.
    eval.maybe_quit(&neovm_eval::emacs_core::eval::RootedScope::current())
        .and_then(neovm_eval::emacs_core::eval::QuitOutcome::into_result)
        .expect("a queued user signal is not a quit");
    assert!(
        !os_signal::pending(),
        "the safe point's drain lowered the bit"
    );
    assert!(eval.maybe_quit_hot_ok(), "and the fast path is back");
    assert_eq!(
        os_signal::pending_count(HandledSignal::Sigusr1),
        1,
        "the queue arm leaves GNU's npending in place"
    );
}

/// The `lib_child_handler` question, exercised now that SIGCHLD is claimed.
///
/// `catch_child_signal` (src/process.c:8645-8662) keeps whatever handler was
/// already installed and calls it as the last line of `handle_child_signal`
/// (`lib_child_handler (sig)`, :7769), *"On POSIXish systems lacking
/// pidfd_open+waitid or using Glib 2.73.1-, Glib needs this to keep track of
/// its own children"*.  On a kernel with `pidfd_open` and a Glib newer than
/// 2.73.2 the hack is not needed and GNU's own `glib_installs_sigchld_handler`
/// stays false (:8705-8731).
///
/// Ledger 208 removed the disposition, which answered the question by never
/// replacing a handler.  456ab01b28 re-added GNU's disposition; this pin
/// installs a handler first and requires `install()` to preserve and call it,
/// rather than merely leaving the signal alone.  The chained delivery also
/// still must not touch `pending_signals`.
#[cfg(unix)]
#[test]
fn this_port_claims_sigchld_and_chains_the_previous_handler() {
    static CHAINED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn previous_child_handler(_signal: libc::c_int) {
        CHAINED.store(true, std::sync::atomic::Ordering::Release);
    }

    // Install the previous handler BEFORE `install()` claims the signal, so it
    // is the one `catch_child_signal`'s equivalent must preserve.
    // SAFETY: `action` is fully initialised; the handler only stores an atomic.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_sigaction = previous_child_handler as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        assert_eq!(
            libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()),
            0,
            "could not install the previous child handler"
        );
    }

    let _report = os_signal::install();
    // SAFETY: `old` is written by `sigaction` before it is read; a null `act`
    // means "query only".
    let disposition = unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        assert_eq!(
            libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut old),
            0,
            "could not read SIGCHLD's disposition"
        );
        old.sa_sigaction
    };
    assert_ne!(
        disposition,
        libc::SIG_DFL,
        "install() must claim SIGCHLD as GNU's `catch_child_signal` does \
         (src/process.c:8645-8662), the entry 456ab01b28 re-added after \
         ledger 208 removed it"
    );
    assert_ne!(
        disposition,
        libc::SIG_IGN,
        "GNU replaces SIG_IGN with a real child handler too \
         (src/process.c:8655-8659)"
    );
    assert_ne!(
        disposition, previous_child_handler as *const () as usize,
        "install() must replace the previous handler, not leave it in place"
    );

    kill_self(libc::SIGCHLD);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !CHAINED.load(std::sync::atomic::Ordering::Acquire)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        CHAINED.load(std::sync::atomic::Ordering::Acquire),
        "the flag-only handler must call GNU's `lib_child_handler (sig)` \
         (src/process.c:7657, :7769); the previous disposition was merely \
         replaced"
    );
    assert!(
        !os_signal::pending(),
        "the chained SIGCHLD delivery still never assigns `pending_signals'"
    );
}

/// A `SA_SIGINFO` predecessor is refused, not called with the wrong ABI.
///
/// GNU's `catch_child_signal` asserts the replaced handler has no
/// `SA_SIGINFO` (src/process.c:8652-8653), but only in a debug build, and its
/// expected predecessors (Glib, GNUstep) are one-argument handlers. A Rust
/// library may install a three-argument SIGCHLD handler; calling it through
/// the one-argument chain is undefined behaviour inside signal context. This
/// port therefore records the flag at install and refuses to chain, with the
/// diagnostic made there rather than in the handler.
#[cfg(unix)]
#[test]
fn this_port_refuses_to_chain_a_siginfo_child_handler() {
    static CALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// # Safety
    /// Installed only as an `SA_SIGINFO` SIGCHLD handler, so the kernel
    /// supplies a valid signal number and the `siginfo_t`/`ucontext_t`
    /// pointers its disposition guarantees. The body only stores an atomic.
    unsafe extern "C" fn previous_siginfo_handler(
        _signal: libc::c_int,
        _info: *mut libc::siginfo_t,
        _context: *mut libc::c_void,
    ) {
        CALLED.store(true, std::sync::atomic::Ordering::Release);
    }

    // SAFETY: `action` is fully initialised with the three-argument ABI and
    // SA_SIGINFO set; the handler only stores an atomic.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_sigaction = previous_siginfo_handler as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
        assert_eq!(
            libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()),
            0,
            "could not install the SA_SIGINFO predecessor"
        );
    }

    let _report = os_signal::install();
    // SAFETY: query only.
    let disposition = unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        assert_eq!(
            libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut old),
            0,
            "could not read SIGCHLD's disposition"
        );
        old.sa_sigaction
    };
    assert_ne!(
        disposition,
        libc::SIG_DFL,
        "install() must still claim SIGCHLD over an SA_SIGINFO predecessor"
    );
    assert_ne!(
        disposition, previous_siginfo_handler as *const () as usize,
        "install() must replace the predecessor"
    );

    kill_self(libc::SIGCHLD);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        !CALLED.load(std::sync::atomic::Ordering::Acquire),
        "the SA_SIGINFO predecessor must not be called through the \
         one-argument chain; that ABI mismatch is undefined behaviour"
    );
    assert!(
        !os_signal::pending(),
        "SIGCHLD still never assigns `pending_signals'"
    );
}

/// A library that claims SIGCHLD after `install()` does not silence Neo.
///
/// GNU calls `catch_child_signal` again after Glib, GNUstep or WebKit touch
/// the disposition (src/xgselect.c:268; src/xwidget.c:382, :3128, :4281,
/// :4303). `reclaim_child_signal` is that re-claim: it restores the latch
/// handler, keeps the foreign one, and chains it on the next delivery.
#[cfg(unix)]
#[test]
fn reclaiming_after_a_foreign_handler_keeps_the_latch_and_chains_it() {
    static FOREIGN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn foreign_child_handler(_signal: libc::c_int) {
        FOREIGN.store(true, std::sync::atomic::Ordering::Release);
    }

    let _ = os_signal::install();

    // A library claims SIGCHLD after the port's install.
    // SAFETY: `action` is fully initialised; the handler only stores an atomic.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_sigaction = foreign_child_handler as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        assert_eq!(
            libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()),
            0,
            "could not install the foreign child handler"
        );
    }

    assert!(
        os_signal::reclaim_child_signal(),
        "the re-claim must install the flag handler again"
    );

    // SAFETY: query only.
    let disposition = unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        assert_eq!(
            libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut old),
            0,
            "could not read SIGCHLD's disposition"
        );
        old.sa_sigaction
    };
    assert_ne!(disposition, libc::SIG_DFL, "the re-claim was lost");
    assert_ne!(
        disposition, foreign_child_handler as *const () as usize,
        "the re-claim must replace the foreign disposition"
    );

    kill_self(libc::SIGCHLD);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !FOREIGN.load(std::sync::atomic::Ordering::Acquire)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // `note_child_signal` stores the latch before it chains, and the chain is
    // the only thing that can set FOREIGN: the chained call proves both that
    // the re-claimed handler ran and that its latch store executed.
    assert!(
        FOREIGN.load(std::sync::atomic::Ordering::Acquire),
        "the re-claimed handler must fire and still chain the foreign handler"
    );
}

#[cfg(unix)]
fn installed_sigchld_action() -> libc::sigaction {
    // SAFETY: query only; `old` is written before it is read.
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        assert_eq!(
            libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut old),
            0,
            "could not read SIGCHLD's disposition"
        );
        old
    }
}

/// SIGCHLD carries GNU's `emacs_sigaction_init` action in batch mode.
///
/// Mask always: SIGALRM, SIGCHLD, SIGWINCH (SIGDANGER where the platform
/// defines it, SIGPROF only with GNU's PROFILER_CPU_SUPPORT); interactive
/// adds SIGINT, SIGQUIT and SIGIO. Flags: this port keeps SA_RESTART in both
/// modes, a recorded deviation from `emacs_sigaction_flags`
/// (src/sysdep.c:1655-1673): the wake is the self-pipe/pidfd, and
/// `epoll_wait` is never restarted whatever the flag says.
#[cfg(unix)]
#[test]
fn sigchld_mask_and_flags_match_gnu_in_batch_mode() {
    os_signal::install_termination(true);
    let action = installed_sigchld_action();
    for sig in [libc::SIGALRM, libc::SIGCHLD, libc::SIGWINCH] {
        assert_eq!(
            // SAFETY: `action.sa_mask` is an initialised signal set.
            unsafe { libc::sigismember(&action.sa_mask, sig) },
            1,
            "batch SIGCHLD mask must contain signal {sig}"
        );
    }
    for sig in [libc::SIGINT, libc::SIGQUIT, libc::SIGIO] {
        assert_eq!(
            // SAFETY: `action.sa_mask` is an initialised signal set.
            unsafe { libc::sigismember(&action.sa_mask, sig) },
            0,
            "batch SIGCHLD mask must not contain interactive signal {sig}"
        );
    }
    assert_ne!(
        action.sa_flags & libc::SA_RESTART,
        0,
        "noninteractive emacs_sigaction_flags sets SA_RESTART"
    );
}

/// The interactive half of the same pin: SIGINT/SIGQUIT/SIGIO are blocked
/// while SIGCHLD runs, and SA_RESTART stays set — the same recorded deviation
/// from GNU's interactive flags, so no blocking call takes a spurious EINTR
/// on every child signal.
#[cfg(unix)]
#[test]
fn sigchld_mask_and_flags_match_gnu_in_interactive_mode() {
    os_signal::install_termination(false);
    let action = installed_sigchld_action();
    for sig in [
        libc::SIGALRM,
        libc::SIGCHLD,
        libc::SIGWINCH,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGIO,
    ] {
        assert_eq!(
            // SAFETY: `action.sa_mask` is an initialised signal set.
            unsafe { libc::sigismember(&action.sa_mask, sig) },
            1,
            "interactive SIGCHLD mask must contain signal {sig}"
        );
    }
    assert_ne!(
        action.sa_flags & libc::SA_RESTART,
        0,
        "this port keeps SA_RESTART interactively (recorded deviation: the \
         self-pipe/pidfd wake, and epoll_wait never restarts)"
    );
}

/// Windows has no POSIX SIGUSR dispositions, so this module must expose no
/// signal entries and must not create an install-time wake mechanism.
#[cfg(windows)]
#[test]
fn windows_does_not_advertise_or_install_user_signals() {
    assert!(os_signal::supported_signals().is_empty());

    let report = os_signal::install();
    assert_eq!(report.installed_count(), 0);
    assert_eq!(report.self_pipe_read_fd(), None);
    assert!(!os_signal::pending());
}

/// P4: our SIGSEGV/SIGBUS actions replace the Rust runtime's stack-overflow
/// handler, and carry the flags the chain back to it needs.
///
/// GNU's `init_signals` runs in `main` after the image is mapped
/// (`PostImageInit::Signals`, src/emacs.c:1951); the Rust runtime's
/// `stack_overflow::init` runs before `main` and installs its detector for
/// SIGSEGV/SIGBUS only when the inherited disposition is SIG_DFL. This port
/// re-installs over it so an external `kill -SEGV` is no longer swallowed.
/// The previous action is captured for the genuine-overflow chain, which is
/// only callable when it carries SA_SIGINFO; SA_ONSTACK keeps a handler in
/// the overflow case off the exhausted stack.
///
/// Process-global state: under nextest each test runs in its own process, so
/// the "before" query below is the runtime's action, not another test's
/// install. (The whole module already depends on that isolation for its
/// termination-latch resets.)
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn sigsegv_and_sigbus_replace_the_runtime_stack_overflow_handler() {
    fn action(sig: libc::c_int) -> libc::sigaction {
        // SAFETY: `action` is written by sigaction before it is read; a null
        // `act` means "query only".
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(sig, std::ptr::null(), &mut action) },
            0,
            "could not read signal {sig}'s disposition"
        );
        action
    }

    let before = [action(libc::SIGSEGV), action(libc::SIGBUS)];
    os_signal::install_termination(false);
    for (index, sig) in [libc::SIGSEGV, libc::SIGBUS].into_iter().enumerate() {
        let previous = &before[index];
        let installed = action(sig);
        assert_ne!(
            previous.sa_sigaction,
            libc::SIG_DFL,
            "signal {sig}: the runtime installed no stack-overflow handler; \
             this test cannot tell a replacement from the default"
        );
        assert_ne!(
            installed.sa_sigaction, previous.sa_sigaction,
            "signal {sig} is still handled by the runtime's stack-overflow \
             handler: an external kill would be swallowed"
        );
        assert_ne!(
            previous.sa_flags & libc::SA_SIGINFO,
            0,
            "signal {sig}: the previous handler is not a SA_SIGINFO handler, \
             so the genuine-overflow chain cannot call it"
        );
        assert_ne!(
            installed.sa_flags & libc::SA_SIGINFO,
            0,
            "signal {sig}'s handler lost SA_SIGINFO; the siginfo classification \
             and the previous-handler chain both need it"
        );
        assert_ne!(
            installed.sa_flags & libc::SA_ONSTACK,
            0,
            "signal {sig}'s handler lost SA_ONSTACK; a stack-overflow fault \
             cannot run a handler on the exhausted stack"
        );
    }
}

/// Read the single-character Linux process state from `/proc/<pid>/stat`
/// (e.g. `'T'` stopped, `'S'`/`'R'` running/sleeping, `'Z'` zombie).
#[cfg(target_os = "linux")]
fn linux_proc_state(pid: i32) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(") ")?.1;
    after_comm.chars().next()
}

/// Regression for #15126 Blocker 1a: when `os_signal::install()` is active
/// (`CHILD_SIGNAL_HANDLER_INSTALLED == true`), a child `SIGSTOP` observed via
/// `(process-status C)` leaves `status_notify_pending == true` while
/// `CHILD_SIGNAL_SEEN` stays `true`. A subsequent `SIGCONT` coalesces into
/// that already-true latch; a wait whose `JUST-THIS-ONE` targets another
/// process runs `record_and_notify_status_changes` (clearing `CHILD_SIGNAL_SEEN`
/// while skipping `C` because `status_notify_pending == true`, then publishing
/// `stop` without re-arming the latch), leaving `(process-status C)` stuck at
/// `stop` forever unless `record_child_status_changes` re-arms the latch.
#[test]
#[cfg(target_os = "linux")]
fn coalesced_sigchld_stop_then_cont_delivers_both_transitions_with_sigchld_installed() {
    let _report = os_signal::install();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let pid_val = eval
        .eval_str(
            "(progn
               (setq neo-stop-cont-events nil)
               (setq neo-stop-cont-proc
                     (make-process
                      :name \"neo-stop-cont\"
                      :command '(\"sleep\" \"30\")
                      :connection-type 'pipe
                      :filter (lambda (_p _s) nil)
                      :sentinel (lambda (p e)
                                  (setq neo-stop-cont-events
                                        (cons (cons (process-status p) e) neo-stop-cont-events)))))
               (setq neo-stop-cont-peer
                     (make-process
                      :name \"neo-stop-cont-peer\"
                      :command '(\"sleep\" \"30\")
                      :connection-type 'pipe
                      :filter (lambda (_p _s) nil)))
               (process-id neo-stop-cont-proc))",
        )
        .expect("spawn child");
    let child_pid = pid_val.as_int().expect("integer pid") as libc::pid_t;

    // 1. Stop the child and observe `(process-status)` once SIGCHLD #1 arrives,
    //    staging `status_notify_pending = true` while `CHILD_SIGNAL_SEEN` stays true.
    // SAFETY: `child_pid` is a live child spawned by this test.
    assert_eq!(unsafe { libc::kill(child_pid, libc::SIGSTOP) }, 0);
    let stop_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let st = eval
            .eval_str("(process-status neo-stop-cont-proc)")
            .expect("process-status stop");
        if st == neovm_value::value::Value::symbol("stop") {
            break;
        }
        assert!(
            std::time::Instant::now() < stop_deadline,
            "child never reached observed stop status (got {st:?})"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // 2. Continue the child BEFORE `status_notify` runs, so SIGCHLD #2
    //    coalesces into `CHILD_SIGNAL_SEEN == true`. Wait for the kernel to
    //    leave `'T'` state so SIGCONT has certainly taken effect.
    // SAFETY: `child_pid` is still our live child.
    assert_eq!(unsafe { libc::kill(child_pid, libc::SIGCONT) }, 0);
    let cont_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while linux_proc_state(child_pid) == Some('T') {
        assert!(
            std::time::Instant::now() < cont_deadline,
            "child stayed in kernel T state after SIGCONT"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    // Give the kernel a brief window to deliver SIGCHLD #2 to the process.
    std::thread::sleep(std::time::Duration::from_millis(30));

    // 3. A `JUST-THIS-ONE` wait on a peer runs `record_and_notify_status_changes`
    //    over all children without initial-polling `neo-stop-cont-proc`.
    //    `record_child_status_changes` must re-arm `CHILD_SIGNAL_SEEN` after
    //    skipping a `status_notify_pending` child so iteration 2 reaps SIGCONT
    //    and publishes BOTH `stop` and `run`.
    let _ = eval
        .eval_str("(accept-process-output neo-stop-cont-peer 0.1 nil t)")
        .expect("accept-process-output peer 1");
    let _ = eval
        .eval_str("(accept-process-output neo-stop-cont-peer 0.1 nil t)")
        .expect("accept-process-output peer 2");
    let final_status = eval
        .eval_str("(process-status neo-stop-cont-proc)")
        .expect("final process-status");
    let events_printed = eval
        .eval_str("(prin1-to-string (nreverse neo-stop-cont-events))")
        .expect("events");
    let _ = eval.eval_str("(delete-process neo-stop-cont-proc)");
    let _ = eval.eval_str("(delete-process neo-stop-cont-peer)");

    assert_eq!(
        final_status,
        neovm_value::value::Value::symbol("run"),
        "coalesced SIGCHLD after SIGSTOP must transition back to 'run (events={events_printed:?})"
    );
    let events_str = events_printed.as_utf8_str().expect("utf8 events");
    assert!(
        events_str.contains("stopped") && events_str.contains("\"run\""),
        "sentinel must receive both stopped and continue (\"run\") events, got {events_str}"
    );
}

/// Regression for #15126 Blocker 1b: coalesced `SIGCHLD` + `pidfd` busy-spin
/// corollary. Child `C` with a grandchild holding stdout open (so pipe never
/// EOFs and `has_readable_process_io == true` once `C` is `'run`) transitions
/// `SIGSTOP` (published) -> `SIGCONT` (observed via `(process-status C)`,
/// staging `status_notify_pending = true` while `CHILD_SIGNAL_SEEN = true`) ->
/// `SIGKILL` (coalescing SIGCHLD #2 while `C` becomes zombie). Calling
/// `(accept-process-output C 0.2)` must deliver `'signal` (killed) and
/// deactivate `pidfd` instead of clearing `CHILD_SIGNAL_SEEN`, publishing
/// `'run`, and leaving `(process-status C)` stuck at `'run` while `pidfd`
/// busy-spins.
#[test]
#[cfg(target_os = "linux")]
fn coalesced_sigchld_stop_then_sigkill_with_grandchild_holding_stdout_delivers_killed() {
    let _report = os_signal::install();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let path_env = std::env::var("PATH").unwrap_or_default();
    let escaped_path = path_env.replace('\\', "\\\\").replace('"', "\\\"");
    let pids = eval
        .eval_str(&format!(
            "(let ((process-environment (cons \"PATH={escaped_path}\" process-environment)))
               (setq neo-kill-events nil
                     neo-kill-out \"\")
               (setq neo-kill-proc
                     (make-process
                      :name \"neo-stop-kill\"
                      :command '(\"sh\" \"-c\" \"sleep 30 & echo $!; exec sleep 30\")
                      :connection-type 'pipe
                      :filter (lambda (_p s) (setq neo-kill-out (concat neo-kill-out s)))
                      :sentinel (lambda (p e)
                                  (setq neo-kill-events
                                        (cons (cons (process-status p) e) neo-kill-events)))))
               (let ((deadline (+ (float-time) 5.0)))
                 (while (and (null (string-match \"\\\\`[0-9]+\\n\" neo-kill-out))
                             (< (float-time) deadline))
                   (accept-process-output neo-kill-proc 0.1)))
               (cons (process-id neo-kill-proc) neo-kill-out))"
        ))
        .expect("spawn child + grandchild");
    let child_pid = pids.cons_car().as_int().expect("child pid") as libc::pid_t;
    let grandchild_out = pids
        .cons_cdr()
        .as_utf8_str()
        .expect("grandchild pid output")
        .to_owned();
    let grandchild_pid: libc::pid_t = grandchild_out
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("parse grandchild pid from {grandchild_out:?}: {e}"));
    assert!(
        grandchild_pid > 0,
        "expected grandchild pid, got {grandchild_pid}"
    );

    // Ensure grandchild is cleaned up even if assertions panic.
    struct GrandchildGuard(libc::pid_t);
    impl Drop for GrandchildGuard {
        fn drop(&mut self) {
            // SAFETY: terminating test-spawned grandchild `sleep 30`.
            unsafe {
                libc::kill(self.0, libc::SIGKILL);
            }
        }
    }
    let _guard = GrandchildGuard(grandchild_pid);

    // 1. Stop child and publish `stop` so `status == 'stop` and
    //    `status_notify_pending == false`.
    // SAFETY: `child_pid` is our live child.
    assert_eq!(unsafe { libc::kill(child_pid, libc::SIGSTOP) }, 0);
    let stop_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let _ = eval
            .eval_str("(accept-process-output neo-kill-proc 0.05)")
            .expect("publish stop");
        let st = eval
            .eval_str("(process-status neo-kill-proc)")
            .expect("process-status stop");
        if st == neovm_value::value::Value::symbol("stop") {
            break;
        }
        assert!(
            std::time::Instant::now() < stop_deadline,
            "child never reached published stop status (got {st:?})"
        );
    }

    // 2. Continue child and observe `(process-status)` once SIGCHLD arrives,
    //    staging `status_notify_pending = true` with `pending_status = 'run`
    //    while `CHILD_SIGNAL_SEEN` stays `true`.
    // SAFETY: `child_pid` is still our live child.
    assert_eq!(unsafe { libc::kill(child_pid, libc::SIGCONT) }, 0);
    let cont_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let st = eval
            .eval_str("(process-status neo-kill-proc)")
            .expect("process-status run");
        if st == neovm_value::value::Value::symbol("run") {
            break;
        }
        assert!(
            std::time::Instant::now() < cont_deadline,
            "child never reached observed run status (got {st:?})"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // 3. Kill child with SIGKILL BEFORE `status_notify` runs, while grandchild
    //    still holds stdout open (so pipe does NOT EOF and once `'run` is
    //    published, `has_readable_process_io == true`).
    // SAFETY: `child_pid` is our live child.
    assert_eq!(unsafe { libc::kill(child_pid, libc::SIGKILL) }, 0);
    let kill_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while linux_proc_state(child_pid) != Some('Z') {
        assert!(
            std::time::Instant::now() < kill_deadline,
            "child did not enter zombie state after SIGKILL"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    std::thread::sleep(std::time::Duration::from_millis(30));

    // 4. `accept-process-output` must publish `'run`, reap SIGKILL, publish
    //    `'signal` (killed), and deactivate `pidfd` without busy-spinning.
    let _ = eval
        .eval_str("(accept-process-output neo-kill-proc 0.2)")
        .expect("accept-process-output 1");
    let _ = eval
        .eval_str("(accept-process-output neo-kill-proc 0.2)")
        .expect("accept-process-output 2");
    let final_status = eval
        .eval_str("(process-status neo-kill-proc)")
        .expect("final process-status");
    let events_printed = eval
        .eval_str("(prin1-to-string (nreverse neo-kill-events))")
        .expect("events");

    assert_eq!(
        final_status,
        neovm_value::value::Value::symbol("signal"),
        "coalesced SIGCHLD SIGKILL with grandchild holding stdout open must deliver 'signal (events={events_printed:?})"
    );
    let events_str = events_printed.as_utf8_str().expect("utf8 events");
    assert!(
        events_str.contains("(signal . ") && events_str.contains("killed"),
        "sentinel must receive killed event, got {events_str}"
    );
}

/// Regression for #15126 Blocker 2b: when `SIGNAL_KEY` (the signal wake pipe)
/// and `NOTIFY_KEY` (`poller.notify()`) are simultaneously ready during a
/// zero-timeout `wait_for_events(..., Duration::ZERO, ...)`, falling back from
/// `poll_zero_timeout_linux` to `poll_events` must NOT lose the `SIGNAL_KEY`
/// wakeup or leave its wake byte undrained.
#[test]
#[cfg(target_os = "linux")]
fn poll_zero_timeout_linux_preserves_signal_key_on_notify_fallback() {
    let report = os_signal::install();
    let read_fd = report
        .self_pipe_read_fd()
        .expect("install created GNU's self-pipe");

    // Drain any prior byte from the self-pipe before constructing Context.
    let mut sink = [0u8; 64];
    loop {
        // SAFETY: nonblocking read of the process-owned self-pipe read end.
        let n = unsafe { libc::read(read_fd, sink.as_mut_ptr().cast(), sink.len()) };
        if n <= 0 {
            break;
        }
    }

    let eval = crate::emacs_core::eval_hook_installers::new_context();

    // Deliver SIGUSR1 and clear the pending counter while leaving the wake byte
    // in the self-pipe, modeling a signal arriving between `os_signal_pending()`
    // and `epoll_wait`.
    kill_self_and_wait(HandledSignal::Sigusr1);
    let _ = os_signal::take_pending();

    // Wait until the handler's write to the self-pipe is visible to poll(2).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let mut pfd = libc::pollfd {
            fd: read_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: valid single `pollfd` pointer and length 1.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "self-pipe never became readable after SIGUSR1"
        );
        std::thread::yield_now();
    }

    // Simultaneously trigger NOTIFY_KEY on the poller so `poll_zero_timeout_linux`
    // sees both SIGNAL_KEY and NOTIFY_KEY and falls back to `poll_events`.
    use neovm_system::emacs_core::process::SystemProcessExt;
    eval.processes()
        .wait_backend
        .poller()
        .expect("poller")
        .notify()
        .expect("notify poller");

    let events = eval
        .processes()
        .wait_for_backend_events(
            std::time::Duration::ZERO,
            neovm_eval::emacs_core::eval::data::process_state::ProcessWaitBackendInterest::NotificationsAndProcesses,
        )
        .expect("wait_for_backend_events");

    assert!(
        events.has_notification_wakeup(),
        "SIGNAL_KEY wakeup was lost across poll_zero_timeout_linux -> poll_events fallback"
    );

    // The self-pipe must also have been drained (no stale wake byte left behind).
    // SAFETY: nonblocking read of the process-owned self-pipe read end.
    let leftover = unsafe { libc::read(read_fd, sink.as_mut_ptr().cast(), sink.len()) };
    assert!(
        leftover < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock,
        "expected self-pipe to be drained, got leftover={leftover}"
    );
}

#[test]
#[cfg(unix)]
fn p2b_r12_l3_child_signal_wake_active_detects_overwritten_sigchld() {
    let _ = os_signal::install();
    assert!(
        os_signal::reclaim_child_signal(),
        "reclaim_child_signal must install note_child_signal"
    );
    assert!(
        os_signal::child_signal_wake_active(),
        "L3: child_signal_wake_active must be true when note_child_signal owns SIGCHLD"
    );

    // Simulate a linked library (e.g. Glib/GNUstep) replacing SIGCHLD before
    // `reclaim_child_signal` runs again.
    let mut dfl: libc::sigaction = unsafe { std::mem::zeroed() };
    dfl.sa_sigaction = libc::SIG_DFL;
    // SAFETY: valid local sigaction for SIGCHLD; restored immediately below.
    assert_eq!(
        unsafe { libc::sigaction(libc::SIGCHLD, &dfl, std::ptr::null_mut()) },
        0
    );
    let active_while_overwritten = os_signal::child_signal_wake_active();
    let reclaimed = os_signal::reclaim_child_signal();
    let active_after_reclaim = os_signal::child_signal_wake_active();

    assert!(
        !active_while_overwritten,
        "L3: child_signal_wake_active must return false when SIGCHLD was overwritten"
    );
    assert!(reclaimed, "L3: reclaim_child_signal must restore SIGCHLD");
    assert!(
        active_after_reclaim,
        "L3: child_signal_wake_active must return true after reclaim_child_signal"
    );
}
