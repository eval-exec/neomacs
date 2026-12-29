#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Oracle parity tests for argv handling.
//!
//! Each test asserts that GNU `emacs` and our `neomacs` produce
//! comparable observable startup state when invoked with the same argv.
//! Every test resolves GNU through the workspace's one oracle resolver
//! (`neomacs_test_oracle::gnu`): `GNU_EMACS_ORACLE_BIN` when set, otherwise
//! the pinned reference checked on the `emacs` found on `PATH`.  A test that
//! cannot resolve an attested oracle fails; it never skips.
//!
//! Background: see `drafts/argv-parity-audit.md` for the ground-truth
//! `standard_args[]` table from `emacs.c:2646-2766` and the per-flag
//! gap analysis these tests gate against.
//!
//! ## Scope today
//!
//! These tests cover both early C-side exits (`--help`, `--version`,
//! `--chdir` failure) and batch startup paths where Lisp observes the
//! sorted/forwarded `command-line-args`. When a parity gap is known, the
//! specific test remains ignored with that gap stated on the test itself.

use neomacs_cli_tests::probes::{CanonicalProbes, ProbeResult};

fn assert_status_eq(neomacs: &ProbeResult, emacs: &ProbeResult, label: &str) {
    assert_eq!(
        neomacs.status, emacs.status,
        "{label}: exit status differs.\nneomacs: {:?}\nemacs: {:?}",
        neomacs, emacs,
    );
}

fn assert_stdout_parity(neomacs: &ProbeResult, emacs: &ProbeResult, label: &str) {
    assert_eq!(
        neomacs.stdout.trim(),
        emacs.stdout.trim(),
        "{label}: stdout differs.\nneomacs stdout: {:?}\nneomacs stderr: {:?}\nemacs stdout: {:?}\nemacs stderr: {:?}",
        neomacs.stdout,
        neomacs.stderr,
        emacs.stdout,
        emacs.stderr,
    );
}

// ---------- enabled today ----------

#[test]
fn batch_read_from_minibuffer_honors_read_and_default_with_stdin() {
    let probes = CanonicalProbes::new();
    let argv = [
        "--quick",
        "--batch",
        "--eval",
        "(prin1 (list (read-from-minibuffer \"\" nil nil t) \
                      (read-from-minibuffer \"\" nil nil t nil \"42\") \
                      (read-from-minibuffer \"\" nil nil nil)))",
    ];
    let stdin = "(a b)\n\nplain\n";
    let n = probes.run_neomacs_with_stdin(&argv, stdin);
    assert_eq!(n.status, 0, "batch minibuffer read failed: {n:?}");
    assert_eq!(n.stdout.trim(), "((a b) 42 \"plain\")", "{n:?}");

    let e = probes.run_oracle_emacs_with_stdin(&argv, stdin);
    assert_status_eq(&n, &e, "batch read-from-minibuffer exit");
    assert_stdout_parity(&n, &e, "batch read-from-minibuffer result");
}

#[test]
fn batch_read_string_command_variable_honor_default_with_stdin() {
    let probes = CanonicalProbes::new();
    let argv = [
        "--quick",
        "--batch",
        "--eval",
        "(prin1 (list (read-string \"\" nil nil '(\"On master: abc\" \"On master: \")) \
                      (read-string \"\" nil nil \"only\") \
                      (read-string \"\" nil nil '(\"first\" \"second\")) \
                      (read-string \"\" nil nil nil) \
                      (read-command \"\" 'forward-char) \
                      (read-variable \"\" 'fill-column)))",
    ];
    let stdin = "\n\ntyped\n\n\n\n";
    let n = probes.run_neomacs_with_stdin(&argv, stdin);
    assert_eq!(
        n.status, 0,
        "batch read-string/command/variable failed: {n:?}"
    );
    assert_eq!(
        n.stdout.trim(),
        "(\"On master: abc\" \"only\" \"typed\" \"\" forward-char fill-column)",
        "{n:?}"
    );

    let e = probes.run_oracle_emacs_with_stdin(&argv, stdin);
    assert_status_eq(&n, &e, "batch read-string/command/variable exit");
    assert_stdout_parity(&n, &e, "batch read-string/command/variable result");
}

#[test]
fn version_flag_exits_zero_and_prints_something() {
    let probes = CanonicalProbes::new();
    // GNU emacs.c:1508 / 2222 — `--version` prints version info and
    // exits 0. We also handle this via `classify_early_cli_action`
    // which short-circuits before `parse_startup_options`.
    let n = probes.run_neomacs(&["--version"]);
    let e = probes.run_oracle_emacs(&["--version"]);
    assert_status_eq(&n, &e, "--version exit");
    assert!(
        !n.stdout.is_empty(),
        "neomacs --version should print to stdout: {n:?}"
    );
    assert!(
        !e.stdout.is_empty(),
        "emacs --version should print to stdout: {e:?}"
    );
}

#[test]
fn help_flag_exits_zero_and_prints_something() {
    let probes = CanonicalProbes::new();
    // GNU emacs.c:1720 — `--help` prints usage and exits 0. We do the
    // same via `classify_early_cli_action`. The exact text differs (we
    // ship our own usage table) but both must exit 0 with non-empty
    // output.
    let n = probes.run_neomacs(&["--help"]);
    let e = probes.run_oracle_emacs(&["--help"]);
    assert_status_eq(&n, &e, "--help exit");
    assert!(!n.stdout.is_empty(), "neomacs --help should print");
    assert!(!e.stdout.is_empty(), "emacs --help should print");
}

#[test]
fn chdir_to_nonexistent_path_fails_with_nonzero_exit() {
    let probes = CanonicalProbes::new();
    // GNU emacs.c:1551 — chdir failure prints "X: Can't chdir to Y: Z"
    // to stderr and exits 1. Phase 3a mirrors this exit path. We don't
    // diff the exact stderr text (GNU prefixes with argv[0], which
    // differs by binary name) — only the non-zero exit and the
    // characteristic "chdir to" prefix.
    let n = probes.run_neomacs(&["--chdir", "/this/path/cannot/possibly/exist", "--batch"]);
    let e = probes.run_oracle_emacs(&["--chdir", "/this/path/cannot/possibly/exist", "--batch"]);
    assert_status_eq(&n, &e, "--chdir failure exit");
    assert_ne!(n.status, 0, "neomacs should exit non-zero on chdir failure");
    assert!(
        n.stderr.contains("chdir to"),
        "neomacs stderr should mention chdir failure: {:?}",
        n.stderr
    );
    assert!(
        e.stderr.contains("chdir to"),
        "emacs stderr should mention chdir failure: {:?}",
        e.stderr
    );
}

#[test]
fn batch_eval_prints_result() {
    let probes = CanonicalProbes::new();
    let argv = ["--batch", "--eval", "(princ (+ 1 2))"];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);
    assert_stdout_parity(&n, &e, "batch eval parity");
}

#[test]
fn chdir_changes_default_directory() {
    let probes = CanonicalProbes::new();
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let dir_str = dir.to_string_lossy().into_owned();
    let argv: Vec<&str> = vec![
        "--batch",
        "--chdir",
        &dir_str,
        "--eval",
        "(princ default-directory)",
    ];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);
    assert_stdout_parity(&n, &e, "chdir parity");
}

#[test]
fn quick_passes_through_to_lisp() {
    let probes = CanonicalProbes::new();
    // -Q must remain in command-line-args after the C-side peek so the
    // Lisp side can also act on it (Phase 3d).
    let argv = [
        "-Q",
        "--batch",
        "--eval",
        "(princ (member \"-Q\" command-line-args))",
    ];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);
    assert_stdout_parity(&n, &e, "-Q peek parity");
}

fn script_args_fixture() -> tempfile::TempDir {
    let fixture = neomacs_test_env::bounded_temp_dir("nv-script-args-")
        .expect("create owned script argument fixture");
    std::fs::write(
        fixture.path().join("args.el"),
        "(princ (format \"%S\\n\" command-line-args-left))\n",
    )
    .expect("write trusted argument-printing script");
    for name in ["a", "b", "-Q"] {
        std::fs::write(
            fixture.path().join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative test fixture path"),
            ),
            b"",
        )
        .expect("write owned plain file");
    }
    fixture
}

#[test]
fn script_quick_options_are_consumed_before_loading() {
    let probes = CanonicalProbes::new();
    let fixture = script_args_fixture();
    let directory = fixture
        .path()
        .canonicalize()
        .expect("canonical fixture path");
    let directory = directory.to_str().expect("UTF-8 fixture path");
    // Let the script return normally: clearing argv or exiting inside it would
    // hide the subsequent Unknown option failure reported in issue #746.
    for quick in ["-Q", "--quick", "-quick"] {
        for options in [[quick, "--batch"], ["--batch", quick]] {
            let argv = [
                "--chdir", directory, options[0], options[1], "--script", "args.el", "a", "b",
            ];
            let e = probes.run_oracle_emacs(&argv);
            assert_eq!(e.status, 0, "GNU script failed for {argv:?}: {e:?}");
            assert_eq!(e.stdout, "(\"a\" \"b\")\n", "GNU argv for {argv:?}: {e:?}");
            let n = probes.run_neomacs(&argv);
            assert_eq!(n.status, 0, "Neomacs script failed for {argv:?}: {n:?}");
            assert_eq!(
                n.stdout, e.stdout,
                "script argv differs for {argv:?}: {n:?}"
            );
        }
    }
}

#[test]
fn script_preserves_literal_quick_option_after_terminator() {
    let probes = CanonicalProbes::new();
    let fixture = script_args_fixture();
    let directory = fixture
        .path()
        .canonicalize()
        .expect("canonical fixture path");
    let directory = directory.to_str().expect("UTF-8 fixture path");
    let argv = ["--chdir", directory, "--script", "args.el", "--", "-Q"];
    let e = probes.run_oracle_emacs(&argv);
    assert_eq!(e.status, 0, "GNU literal script argument failed: {e:?}");
    assert_eq!(
        e.stdout, "(\"--\" \"-Q\")\n",
        "GNU literal script argv: {e:?}"
    );
    let n = probes.run_neomacs(&argv);
    assert_eq!(n.status, 0, "Neomacs literal script argument failed: {n:?}");
    assert_eq!(n.stdout, e.stdout, "literal script argv differs: {n:?}");
}

#[test]
fn scripteval_quick_options_are_consumed_before_evaluation() {
    let probes = CanonicalProbes::new();
    let fixture = script_args_fixture();
    let directory = fixture
        .path()
        .canonicalize()
        .expect("canonical fixture path");
    let directory = directory.to_str().expect("UTF-8 fixture path");
    // GNU emacs.c:2132-2140 also re-sorts the -x -> -scripteval rewrite.
    // The trusted fixture's final princ returns a string, so GNU's script
    // evaluator exits 0 rather than treating a numeric result as an exit code.
    for argv in [
        ["--chdir", directory, "-Q", "-x", "args.el", "a", "b"],
        ["--chdir", directory, "-x", "args.el", "-Q", "a", "b"],
    ] {
        let e = probes.run_oracle_emacs(&argv);
        assert_eq!(e.status, 0, "GNU -x failed for {argv:?}: {e:?}");
        assert_eq!(
            e.stdout, "(\"a\" \"b\")\n",
            "GNU -x argv for {argv:?}: {e:?}"
        );
        let n = probes.run_neomacs(&argv);
        assert_eq!(n.status, 0, "Neomacs -x failed for {argv:?}: {n:?}");
        assert_eq!(n.stdout, e.stdout, "-x argv differs for {argv:?}: {n:?}");
    }
}

#[test]
fn no_site_lisp_drops_site_lisp_from_load_path() {
    let probes = CanonicalProbes::new();
    let argv = [
        "--no-site-lisp",
        "--batch",
        "--eval",
        "(princ (catch 'found (dolist (p load-path nil) (when (and (stringp p) (string-match-p \"site-lisp\" p)) (throw 'found t)))))",
    ];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);
    assert_stdout_parity(&n, &e, "--no-site-lisp parity");
}

#[test]
fn batch_implies_noninteractive() {
    let probes = CanonicalProbes::new();
    let argv = ["--batch", "--eval", "(princ (if noninteractive 't 'nil))"];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);
    assert_stdout_parity(&n, &e, "--batch noninteractive parity");
}

#[test]
fn sort_args_orders_options_canonically() {
    let probes = CanonicalProbes::new();
    // The sort_args (Phase 2) parity check: any permutation of the
    // same flag set must produce the same canonical command-line-args
    // when walked by lisp/startup.el.
    // Skip argv[0]: Cargo invokes Neomacs by full test binary path while
    // the oracle is usually invoked as just `emacs`.
    let probe = "(princ (mapconcat 'identity (cdr command-line-args) \"|\"))";
    let argv_a = ["--batch", "-Q", "--eval", probe];
    let argv_b = ["-Q", "--batch", "--eval", probe];

    let na = probes.run_neomacs(&argv_a);
    let nb = probes.run_neomacs(&argv_b);
    let ea = probes.run_oracle_emacs(&argv_a);
    let eb = probes.run_oracle_emacs(&argv_b);

    assert_stdout_parity(&na, &ea, "sort_args parity (variant a)");
    assert_stdout_parity(&nb, &eb, "sort_args parity (variant b)");
    assert_eq!(
        na.stdout.trim(),
        nb.stdout.trim(),
        "neomacs sort_args should canonicalize ordering across permutations"
    );
}

#[test]
fn double_dash_terminator_passes_through() {
    let probes = CanonicalProbes::new();
    let argv = [
        "--batch",
        "--eval",
        "(princ (member \"literal-arg\" command-line-args))",
        "--",
        "literal-arg",
    ];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);
    assert_stdout_parity(&n, &e, "-- terminator parity");
}

/// A `--batch` session must never run `emacs-startup-hook`.
///
/// `lisp/startup.el:784-818` (GNU `:774-808`) is one `unwind-protect` whose body is
/// `(command-line)` and whose cleanup ends in
/// `(unless inhibit-startup-hooks (run-hooks 'emacs-startup-hook
/// 'term-setup-hook))`.  `command-line` finishes processing `--load`/`--eval`
/// in `command-line-1` and then hits `:1757` (GNU `:1739`):
///
/// ```elisp
///   ;; If -batch, terminate after processing the command options.
///   (if noninteractive (kill-emacs t))
/// ```
///
/// GNU's `Fkill_emacs` is `attributes: noreturn` (src/emacs.c:2974) and ends
/// in `exit (exit_code)` (:3088), so the cleanup never runs and neither hook
/// fires in a batch session.  A port whose `kill-emacs` unwinds the specpdl instead runs
/// both -- after the last `--eval` and after `kill-emacs-hook` -- which is
/// what `parity_tests::affe::affe_backend_package_batch` was failing on
/// (ledger 203).
#[test]
fn batch_never_runs_emacs_startup_hook() {
    let probes = CanonicalProbes::new();
    let probe = "(progn \
                   (add-hook 'emacs-startup-hook \
                             (lambda () (princ \"STARTUP-HOOK-RAN\"))) \
                   (add-hook 'term-setup-hook \
                             (lambda () (princ \"TERM-SETUP-HOOK-RAN\"))) \
                   (princ \"EVAL-DONE\"))";
    let argv = ["--batch", "--quick", "--eval", probe];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);
    assert_stdout_parity(&n, &e, "batch emacs-startup-hook parity");
    assert_eq!(
        e.stdout.trim(),
        "EVAL-DONE",
        "GNU's batch kill-emacs is noreturn, so neither hook runs"
    );
    assert_status_eq(&n, &e, "batch emacs-startup-hook exit");
}

/// The same contract in the shape the package corpus actually hit.
///
/// `affe-backend.el` ends with `(add-hook 'emacs-startup-hook
/// #'affe-backend--setup)`, and `affe-backend--setup`'s first form is
/// `(set-process-coding-system server-process ...)`.  `server-process` is
/// `server.el`'s `defvar`, `nil` in a session that never started a server, so
/// running that hook at all signals `Wrong type argument: processp, nil` after
/// every probe in the batch has already passed -- and takes the exit status to
/// 255 with it.
#[test]
fn batch_startup_hook_signal_cannot_reach_a_completed_session() {
    let probes = CanonicalProbes::new();
    let probe = "(progn \
                   (require 'server) \
                   (add-hook 'emacs-startup-hook \
                             (lambda () \
                               (set-process-coding-system server-process \
                                                          'utf-8 'utf-8))) \
                   (princ \"ALL-PROBES-PASSED\"))";
    let argv = ["--batch", "--quick", "--eval", probe];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);
    assert_stdout_parity(&n, &e, "affe teardown shape stdout");
    assert_eq!(e.status, 0, "GNU completes this batch session cleanly");
    assert_status_eq(&n, &e, "affe teardown shape exit");
    assert!(
        !n.stderr.contains("processp"),
        "neomacs must not signal out of a hook GNU never runs: {:?}",
        n.stderr
    );
}

/// Strip the un-dumped `loadup.el` progress banner that a debug `neomacs`
/// binary prints to stderr before `"Back to top level\n"` when no matching
/// debug `.pdmp` is present.  Dumped release binaries emit none of this.
fn strip_debug_loadup_stderr(stderr: &str) -> &str {
    const MARKER: &str = "Back to top level\n";
    if stderr.contains("Finding pointers to doc strings...") {
        if let Some(pos) = stderr.rfind(MARKER) {
            return &stderr[pos + MARKER.len()..];
        }
    }
    stderr
}

/// Normalize blank-line differences on stderr (`noninteractive_need_newline` in
/// GNU `src/xdisp.c:12593` prepends a leading blank line before the first batch
/// `message` after `princ`, which is a separate `print.c`/`xdisp.c` seam).
fn assert_stderr_parity(neomacs: &ProbeResult, emacs: &ProbeResult, label: &str) {
    assert_eq!(
        strip_debug_loadup_stderr(&neomacs.stderr).trim(),
        emacs.stderr.trim(),
        "{label}: stderr differs.\nneomacs stdout: {:?}\nneomacs stderr: {:?}\nemacs stdout: {:?}\nemacs stderr: {:?}",
        neomacs.stdout,
        neomacs.stderr,
        emacs.stdout,
        emacs.stderr,
    );
}

/// GNU `top_level_2` (src/keyboard.c:1170-1184) installs
/// `push_handler_bind (list1 (Qerror), Qdebug_early__handler, 0)` around
/// `Feval (Vtop_level, Qt)` when `noninteractive` is true.  An uncaught batch
/// error therefore prints the `debug-early` header and Lisp backtrace frames
/// (`lisp/emacs-lisp/debug-early.el:88-123`) before `cmd_error` reports the
/// error message and exits with 255.
#[test]
fn batch_uncaught_error_prints_debug_early_backtrace_like_gnu() {
    let probes = CanonicalProbes::new();
    let probe = "(progn \
                   (defun bt-inner (x) (plist-put x :a 1)) \
                   (defun bt-outer (y) (bt-inner y)) \
                   (bt-outer (list 4)))";
    let argv = ["--batch", "-Q", "--eval", probe];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);

    assert_eq!(e.status, 255, "GNU batch uncaught error exits 255: {e:?}");
    assert_status_eq(&n, &e, "batch uncaught --eval exit");
    assert_stdout_parity(&n, &e, "batch uncaught --eval backtrace stdout");
    assert_stderr_parity(&n, &e, "batch uncaught --eval stderr");
    assert!(
        n.stdout.contains("Error: wrong-type-argument (plistp (4))")
            && n.stdout.contains("plist-put((4) :a 1)")
            && n.stdout.contains("bt-inner((4))")
            && n.stdout.contains("bt-outer((4))"),
        "expected debug-early backtrace on stdout: {n:?}"
    );
    assert!(
        n.stderr.contains("debug-early-backtrace...done")
            && n.stderr.contains("Wrong type argument: plistp, (4)"),
        "expected debug-early completion and error message on stderr: {n:?}"
    );

    // Same contract through `-l FILE` (package CI failure shape).
    let dir = tempfile::tempdir().expect("create temp dir for -l backtrace probe");
    let script = dir.path().join("batch-bt-probe.el");
    std::fs::write(
        &script,
        ";;; -*- lexical-binding: t -*-\n\
         (defun bt-file-inner (x) (plist-put x :a 1))\n\
         (defun bt-file-outer (y) (bt-file-inner y))\n\
         (bt-file-outer (list 4))\n",
    )
    .expect("write probe script");
    let script_str = script.to_str().expect("utf-8 script path");
    let argv_file = ["--batch", "-Q", "-l", script_str];
    let nf = probes.run_neomacs(&argv_file);
    let ef = probes.run_oracle_emacs(&argv_file);
    assert_status_eq(&nf, &ef, "batch uncaught -l exit");
    assert_stdout_parity(&nf, &ef, "batch uncaught -l backtrace stdout");
    assert_stderr_parity(&nf, &ef, "batch uncaught -l stderr");
}

/// Setting `backtrace-on-error-noninteractive` to nil suppresses
/// `debug-early--handler` (`lisp/emacs-lisp/debug-early.el:120-123`).
#[test]
fn batch_uncaught_error_respects_backtrace_on_error_noninteractive_nil() {
    let probes = CanonicalProbes::new();
    let probe = "(progn \
                   (setq backtrace-on-error-noninteractive nil) \
                   (defun bt-inner (x) (plist-put x :a 1)) \
                   (bt-inner (list 4)))";
    let argv = ["--batch", "-Q", "--eval", probe];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);

    assert_status_eq(&n, &e, "batch backtrace-on-error-noninteractive=nil exit");
    assert_stdout_parity(&n, &e, "batch backtrace-on-error-noninteractive=nil stdout");
    assert_stderr_parity(&n, &e, "batch backtrace-on-error-noninteractive=nil stderr");
    assert!(
        n.stdout.is_empty(),
        "expected no backtrace on stdout: {n:?}"
    );
    assert_eq!(
        strip_debug_loadup_stderr(&n.stderr).trim(),
        "Wrong type argument: plistp, (4)",
        "{n:?}"
    );
}

/// GNU `signal_or_quit` (`src/eval.c:1949-1952`) builds one error cons object
/// shared by `HANDLER_BIND` and `maybe_call_debugger`, so `debug-early--handler`
/// recording `debugger--last-error` suppresses a duplicate backtrace in `debug`
/// (`lisp/emacs-lisp/debug.el:156-158`) when `debug-on-error` is also `t`.
#[test]
fn batch_uncaught_error_with_debug_on_error_does_not_duplicate_backtrace() {
    let probes = CanonicalProbes::new();
    let probe = "(progn \
                   (setq debug-on-error t) \
                   (defun bt-inner (x) (plist-put x :a 1)) \
                   (bt-inner (list 4)))";
    let argv = ["--batch", "-Q", "--eval", probe];
    let n = probes.run_neomacs(&argv);
    let e = probes.run_oracle_emacs(&argv);

    assert_status_eq(&n, &e, "batch debug-on-error=t exit");
    assert_stdout_parity(&n, &e, "batch debug-on-error=t stdout");
    assert_stderr_parity(&n, &e, "batch debug-on-error=t stderr");
    assert!(
        !n.stderr.contains("Debugger entered--Lisp error"),
        "must not print duplicate debugger backtrace when debug-early already ran: {n:?}"
    );
}

/// Errors caught by an inner `condition-case` never reach `top_level_2`'s outer
/// `handler-bind`, and `quit` does not match `(error)` (`src/eval.c:1996-2039`).
#[test]
fn batch_caught_error_and_quit_do_not_trigger_debug_early_handler() {
    let probes = CanonicalProbes::new();
    let caught =
        "(condition-case e (plist-put (list 4) :a 1) (error (princ (format \"CAUGHT:%S\" e))))";
    let argv_caught = ["--batch", "-Q", "--eval", caught];
    let nc = probes.run_neomacs(&argv_caught);
    let ec = probes.run_oracle_emacs(&argv_caught);
    assert_status_eq(&nc, &ec, "batch caught error exit");
    assert_stdout_parity(&nc, &ec, "batch caught error stdout");
    assert_stderr_parity(&nc, &ec, "batch caught error stderr");

    let argv_quit = ["--batch", "-Q", "--eval", "(signal 'quit nil)"];
    let nq = probes.run_neomacs(&argv_quit);
    let eq = probes.run_oracle_emacs(&argv_quit);
    assert_status_eq(&nq, &eq, "batch quit exit");
    assert_stdout_parity(&nq, &eq, "batch quit stdout");
    assert_stderr_parity(&nq, &eq, "batch quit stderr");
}

fn strip_loadup_banner(stderr: &str) -> &str {
    // Debug test builds without a prebuilt `.pdmp` run `loadup.el` and emit
    // "Loading ..." lines ending in "Back to top level\n" on stderr before
    // processing user `--eval` forms.
    const MARKER: &str = "Back to top level\n";
    if (stderr.starts_with("Dump mode:") || stderr.starts_with("Loading "))
        && let Some(idx) = stderr.find(MARKER)
    {
        return &stderr[idx + MARKER.len()..];
    }
    stderr
}

/// GNU `noninteractive_need_newline` (`src/print.c:335,408`,
/// `src/xdisp.c:654,12593-12597`): in batch mode, printing to `stdout`
/// (`princ`/`prin1`/`print`/`terpri`/`write-char` with `standard-output` t/nil)
/// sets `noninteractive_need_newline = true`, so the next non-inhibited
/// `message` to `stderr` prepends a leading `\n` and clears the flag.
#[test]
fn batch_message_after_stdout_print_prepends_stderr_newline_exact_bytes() {
    let probes = CanonicalProbes::new();
    let cases = [
        ("message-only", "(message \"A\")"),
        ("princ-no-nl", "(progn (princ \"OUT\") (message \"MSG\"))"),
        (
            "princ-with-nl-two-msgs",
            "(progn (princ \"OUT\\n\") (message \"M1\") (message \"M2\"))",
        ),
        ("princ-empty", "(progn (princ \"\") (message \"MSG\"))"),
        ("terpri", "(progn (terpri) (message \"MSG\"))"),
        ("print", "(progn (print 42) (message \"MSG\"))"),
        (
            "write-char-inhibit-message",
            "(progn (write-char ?x) (let ((inhibit-message t)) (message \"SKIP\")) (message \"M2\"))",
        ),
        (
            "princ-then-msg-nil",
            "(progn (princ \"OUT\") (message nil))",
        ),
        (
            "princ-then-msg-nil-cursor-in-echo-area",
            "(progn (princ \"OUT\") (let ((cursor-in-echo-area t)) (message nil)))",
        ),
        // GNU's `putchar (07)` does not set the flag.
        (
            "ding",
            "(progn (ding) (ding t) (self-insert-command 1 'x) (message \"MSG\"))",
        ),
        (
            "princ-to-buffer-no-leading-nl",
            "(progn (with-temp-buffer (princ \"BUF\" (current-buffer))) (message \"MSG\"))",
        ),
    ];

    for (label, form) in cases {
        let argv = ["--quick", "--batch", "--eval", form];
        let n = probes.run_neomacs(&argv);
        let e = probes.run_oracle_emacs(&argv);
        assert_status_eq(&n, &e, label);
        assert_eq!(
            n.stdout, e.stdout,
            "{label}: exact stdout bytes differ.\nneomacs: {:?}\nemacs: {:?}",
            n.stdout, e.stdout
        );
        let n_stderr = strip_loadup_banner(&n.stderr);
        assert_eq!(
            n_stderr, e.stderr,
            "{label}: exact stderr bytes differ.\nneomacs: {:?}\nemacs: {:?}",
            n_stderr, e.stderr
        );
    }
}
