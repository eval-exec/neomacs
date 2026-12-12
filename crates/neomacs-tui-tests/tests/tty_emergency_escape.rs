#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! GNU Emacs `handle_interrupt` (`src/keyboard.c:12618-12711`) controlling-TTY
//! 2nd-`C-g` emergency escape oracle test.
//!
//! When `quit-flag` is already non-nil (for example under `(let ((inhibit-quit t)) ...)`),
//! a 2nd `C-g` on an active controlling TTY resets terminal modes, suspends the
//! process group with `SIGTSTP`, and on `SIGCONT` prompts on the controlling TTY
//! for `Auto-save? (y or n) `, `Abort (and dump core)? (y or n) `, and
//! `Continuing...`.
//!
//! Each editor is launched inside a minimal POSIX job-control parent in the
//! PTY's session (`setpgid` + `tcsetpgrp`), matching an interactive shell so
//! the editor's process group is NOT orphaned (POSIX discards default `SIGTSTP`
//! in an orphaned process group).
#![cfg(unix)]

use neomacs_tui_tests::{TuiLaunch, TuiProcessOutcome, TuiSession, TuiTerminalConfig};
use std::path::Path;
use std::time::Duration;

const JOB_CONTROL_HELPER: &str = r#"import os, resource, signal, sys, time
signal.signal(signal.SIGTTOU, signal.SIG_IGN)
signal.signal(signal.SIGTTIN, signal.SIG_IGN)
stopped_path, resume_path, status_path, disable_core = sys.argv[1:5]
cmd = sys.argv[5:]

def write_atomic(path, text):
    tmp = f"{path}.tmp.{os.getpid()}"
    with open(tmp, "w") as f:
        f.write(text)
    os.replace(tmp, path)

# Synchronize process-group creation and tcsetpgrp BEFORE the child restores
# SIGTTOU/SIGTTIN and calls execvp. Without this barrier:
# 1. If the child reaches execvp before the parent calls setpgid(pid, pid),
#    POSIX fails the parent's setpgid with EACCES, crashing this helper and
#    orphaning the editor's process group (so POSIX discards SIGTSTP).
# 2. If the child execs before tcsetpgrp(0, pid), the editor's initial TTY
#    access stops it with SIGTTOU before the probe enters inhibit-quit.
r_fd, w_fd = os.pipe()
pid = os.fork()
if pid == 0:
    os.close(w_fd)
    os.setpgid(0, 0)
    os.read(r_fd, 1)
    os.close(r_fd)
    signal.signal(signal.SIGTTOU, signal.SIG_DFL)
    signal.signal(signal.SIGTTIN, signal.SIG_DFL)
    if disable_core == "1":
        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    os.execvp(cmd[0], cmd)
os.close(r_fd)
try:
    os.setpgid(pid, pid)
except (ProcessLookupError, PermissionError):
    pass
os.tcsetpgrp(0, pid)
os.write(w_fd, b"g")
os.close(w_fd)
while True:
    _, st = os.waitpid(pid, os.WUNTRACED)
    if os.WIFSTOPPED(st):
        sig = os.WSTOPSIG(st)
        os.tcsetpgrp(0, os.getpgrp())
        write_atomic(stopped_path, str(sig))
        while not os.path.exists(resume_path):
            time.sleep(0.01)
        os.tcsetpgrp(0, pid)
        os.kill(-pid, signal.SIGCONT)
        continue
    if os.WIFSIGNALED(st):
        out = f"signal:{os.WTERMSIG(st)}"
    elif os.WIFEXITED(st):
        out = f"exit:{os.WEXITSTATUS(st)}"
    else:
        out = f"other:{st}"
    write_atomic(status_path, out)
    sys.exit(0)
"#;

const CONTINUE_PROBE: &str = r#";;; -*- lexical-binding: nil; -*-
(let* ((dir (getenv "EE_DIR"))
       (target (expand-file-name "draft.txt" dir))
       (ready (expand-file-name "ready" dir))
       (done (expand-file-name "done" dir))
       (inside (expand-file-name "inside" dir))
       (after (expand-file-name "after" dir)))
  (find-file target)
  (auto-save-mode 1)
  (insert "unsaved emergency escape line\n")
  (let ((outcome
         (condition-case err
             (progn
               (let ((inhibit-quit t))
                 (with-temp-file ready
                   (insert "ready\n"))
                 (while (not (file-exists-p done))
                   (sleep-for 0.02))
                 (with-temp-file inside
                   (prin1 (list (and quit-flag t) (and inhibit-quit t))
                          (current-buffer))))
               ;; Force a quit safe point right after inhibit-quit unbinds.
               (sleep-for 0)
               'no-quit)
           (quit (list 'caught-quit (car err))))))
    (with-temp-file after
      (prin1 outcome (current-buffer))))
  (set-buffer-modified-p nil)
  (kill-emacs 0))
"#;

const MODE_STRINGS_PROBE: &str = r#";;; -*- lexical-binding: nil; -*-
(let* ((dir (getenv "EE_DIR"))
       (ready (expand-file-name "ready" dir))
       (done (expand-file-name "done" dir)))
  (push "<EE-RESET-1>" (terminal-parameter nil 'tty-mode-reset-strings))
  (push 42 (terminal-parameter nil 'tty-mode-reset-strings))
  (push "<EE-RESET-2>" (terminal-parameter nil 'tty-mode-reset-strings))
  (push "<EE-SET-1>" (terminal-parameter nil 'tty-mode-set-strings))
  (push 99 (terminal-parameter nil 'tty-mode-set-strings))
  (push "<EE-SET-2>" (terminal-parameter nil 'tty-mode-set-strings))
  (condition-case nil
      (progn
        (let ((inhibit-quit t))
          (with-temp-file ready
            (insert "ready\n"))
          (while (not (file-exists-p done))
            (sleep-for 0.02)))
        (sleep-for 0))
    (quit nil))
  (kill-emacs 0))
"#;

const ABORT_PROBE: &str = r#";;; -*- lexical-binding: nil; -*-
(let* ((dir (getenv "EE_DIR"))
       (target (expand-file-name "draft.txt" dir))
       (ready (expand-file-name "ready" dir))
       (kill-marker (expand-file-name "kill-hook-ran" dir))
       (autosave-marker (expand-file-name "auto-save-hook-ran" dir)))
  (add-hook 'kill-emacs-hook
            (lambda ()
              (with-temp-file kill-marker (insert "ran\n"))))
  (add-hook 'auto-save-hook
            (lambda ()
              (with-temp-file autosave-marker (insert "ran\n"))))
  (find-file target)
  (auto-save-mode 1)
  (insert "unsaved abort line\n")
  (let ((inhibit-quit t))
    (with-temp-file ready
      (insert "ready\n"))
    (while t
      (sleep-for 0.02))))
"#;

fn wait_for_file(path: &Path, session: &mut TuiSession, timeout: Duration) -> bool {
    let cap = neomacs_tui_tests::HangCap::new(timeout);
    while !path.exists() {
        if cap.is_expired() {
            return false;
        }
        session.read(Duration::from_millis(20));
    }
    true
}

fn wait_for_stopped_in_regex(
    stopped: &Path,
    session: &mut TuiSession,
    timeout: Duration,
    is_gnu: bool,
) -> bool {
    let cap = neomacs_tui_tests::HangCap::new(timeout);
    let mut polls = 0u32;
    let mut retries = 0u32;
    while !stopped.exists() {
        if cap.is_expired() {
            return false;
        }
        session.read(Duration::from_millis(20));
        polls += 1;
        // GNU 31.1 `probably_quit()` (`src/eval.c:1887-1895`) calls
        // `inhibit_garbage_collection()` + `unbind_to(gc_count, Qnil)` on every
        // regex `jump:`/`fail:` while `Vquit_flag = Qt`; an async `SIGINT`
        // (`C-g`) landing during `unbind_to`'s `Vquit_flag = Qnil` window
        // (`src/eval.c:3940`) is silently absorbed by `handle_interrupt(1)`
        // (`src/keyboard.c:12622`) ~50% of the time. Retry only for GNU every
        // ~100ms (up to 12 times); Neomacs MUST stop on the single 2nd C-g.
        if is_gnu && retries < 12 && polls % 5 == 0 && !stopped.exists() {
            session.send(b"\x07");
            retries += 1;
        }
    }
    true
}

fn assert_file_absent_during_soak(path: &Path, session: &mut TuiSession, context: &str) {
    let _soak = neomacs_tui_tests::NegativeSoak::observe(
        Duration::from_secs(1),
        Duration::from_millis(20),
        || {
            session.read(Duration::from_millis(20));
            assert!(!path.exists(), "{context}");
        },
    );
}

fn spawn_job_controlled_editor(
    program: &Path,
    name: &str,
    dir: &Path,
    script: &Path,
    stopped: &Path,
    resume: &Path,
    status: &Path,
    disable_core: bool,
) -> TuiSession {
    let helper = dir.join("job_control.py");
    std::fs::write(&helper, JOB_CONTROL_HELPER).expect("write job-control helper");
    let launch = TuiLaunch::new("python3")
        .arg("-I")
        .arg(&helper)
        .arg(stopped)
        .arg(resume)
        .arg(status)
        .arg(if disable_core { "1" } else { "0" })
        .arg(program)
        .arg("-nw")
        .arg("-Q")
        .arg("-l")
        .arg(script)
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .env("EE_DIR", dir);

    TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new("xterm-256color", 24, 80),
    )
}

#[derive(Debug, PartialEq, Eq)]
struct ContinueObservation {
    stop_signal: i32,
    saw_resume_before_sigcont: bool,
    saw_resuming: bool,
    saw_autosave_prompt: bool,
    saw_autosave_done: bool,
    saw_abort_prompt: bool,
    saw_continuing: bool,
    autosave_contents: String,
    inside_state: String,
    after_outcome: String,
    child_status: String,
}

fn run_continue_case(program: &Path, name: &str) -> ContinueObservation {
    let dir = neomacs_tui_tests::TuiTempDirectory::new("tty-ee-cont-");
    let script = dir.path().join("probe.el");
    let ready = dir.path().join("ready");
    let stopped = dir.path().join("stopped");
    let resume = dir.path().join("resume");
    let status = dir.path().join("status");
    let done = dir.path().join("done");
    let inside = dir.path().join("inside");
    let after = dir.path().join("after");
    let autosave_file = dir.path().join("#draft.txt#");
    std::fs::write(&script, CONTINUE_PROBE).expect("write continue probe");

    let mut session = spawn_job_controlled_editor(
        program,
        name,
        dir.path(),
        &script,
        &stopped,
        &resume,
        &status,
        false,
    );
    assert!(
        wait_for_file(&ready, &mut session, Duration::from_secs(30)),
        "{name} did not enter inhibit-quit loop\nscreen:\n{}\nraw:\n{}",
        session.text_grid().join("\n"),
        String::from_utf8_lossy(session.recent_output()),
    );

    // 1st C-g under inhibit-quit sets quit-flag = t without stopping the process.
    session.clear_recent_output();
    session.send(b"\x07");
    assert_file_absent_during_soak(
        &stopped,
        &mut session,
        &format!("{name} must not stop on the 1st C-g"),
    );

    // 2nd C-g while quit-flag is non-nil triggers emergency escape and SIGTSTP.
    session.send(b"\x07");
    assert!(
        wait_for_file(&stopped, &mut session, Duration::from_secs(10)),
        "{name} did not stop with SIGTSTP on 2nd C-g\nscreen:\n{}\nraw:\n{}",
        session.text_grid().join("\n"),
        String::from_utf8_lossy(session.recent_output()),
    );
    let stop_signal: i32 = std::fs::read_to_string(&stopped)
        .expect("read stop signal")
        .trim()
        .parse()
        .expect("parse stop signal");
    assert_eq!(stop_signal, libc::SIGTSTP, "{name} stop signal");

    // While stopped, the resume prompt must not have been emitted yet.
    session.read(Duration::from_millis(100));
    let saw_resume_before_sigcont = session
        .recent_output()
        .windows(b"Emacs is resuming".len())
        .any(|w| w == b"Emacs is resuming");

    // Resume with SIGCONT and answer Auto-save=y, Abort=n.
    session.clear_recent_output();
    std::fs::write(&resume, "go\n").expect("signal SIGCONT");

    let saw_resuming = session.wait_for_raw_output(
        b"Emacs is resuming after an emergency escape.",
        Duration::from_secs(10),
    );
    let saw_autosave_prompt =
        session.wait_for_raw_output(b"Auto-save? (y or n) ", Duration::from_secs(10));
    assert!(
        saw_resuming && saw_autosave_prompt,
        "{name} missing resume/auto-save prompt; raw:\n{}",
        String::from_utf8_lossy(session.recent_output()),
    );

    session.send(b"y\n");
    let saw_autosave_done = session.wait_for_raw_output(b"Auto-save done", Duration::from_secs(10));
    let saw_abort_prompt =
        session.wait_for_raw_output(b"Abort (and dump core)? (y or n) ", Duration::from_secs(10));
    assert!(
        saw_autosave_done && saw_abort_prompt,
        "{name} missing Auto-save done / Abort prompt; raw:\n{}",
        String::from_utf8_lossy(session.recent_output()),
    );
    let autosave_contents = std::fs::read_to_string(&autosave_file).unwrap_or_else(|err| {
        panic!(
            "{name} did not write auto-save file {}: {err}",
            autosave_file.display()
        )
    });

    session.send(b"n\n");
    let saw_continuing = session.wait_for_raw_output(b"Continuing...", Duration::from_secs(10));
    assert!(
        saw_continuing,
        "{name} missing Continuing...; raw:\n{}",
        String::from_utf8_lossy(session.recent_output()),
    );

    // Let the inhibit-quit loop finish cleanly.
    std::fs::write(&done, "done\n").expect("write done sentinel");
    assert_eq!(
        session.run_to_completion(Duration::from_secs(20)),
        TuiProcessOutcome::Exited,
        "{name} did not exit cleanly after Continuing..."
    );

    let inside_state = std::fs::read_to_string(&inside).expect("read inside state");
    let after_outcome = std::fs::read_to_string(&after).expect("read after outcome");
    let child_status = std::fs::read_to_string(&status).expect("read child status");
    ContinueObservation {
        stop_signal,
        saw_resume_before_sigcont,
        saw_resuming,
        saw_autosave_prompt,
        saw_autosave_done,
        saw_abort_prompt,
        saw_continuing,
        autosave_contents,
        inside_state,
        after_outcome,
        child_status,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct AbortObservation {
    stop_signal: i32,
    child_status: String,
    lock_existed_before_abort: bool,
    lock_exists_after_abort: bool,
    autosave_existed_before_abort: bool,
    autosave_contents: Option<String>,
    kill_hook_ran: bool,
    auto_save_hook_ran: bool,
    saw_fatal_error_line: bool,
}

fn run_abort_case(program: &Path, name: &str) -> AbortObservation {
    let dir = neomacs_tui_tests::TuiTempDirectory::new("tty-ee-abort-");
    let script = dir.path().join("probe.el");
    let ready = dir.path().join("ready");
    let stopped = dir.path().join("stopped");
    let resume = dir.path().join("resume");
    let status = dir.path().join("status");
    let autosave_file = dir.path().join("#draft.txt#");
    let lock_file = dir.path().join(".#draft.txt");
    let kill_hook_marker = dir.path().join("kill-hook-ran");
    let auto_save_hook_marker = dir.path().join("auto-save-hook-ran");
    std::fs::write(&script, ABORT_PROBE).expect("write abort probe");

    let mut session = spawn_job_controlled_editor(
        program,
        name,
        dir.path(),
        &script,
        &stopped,
        &resume,
        &status,
        true,
    );
    assert!(
        wait_for_file(&ready, &mut session, Duration::from_secs(30)),
        "{name} did not enter inhibit-quit loop\nscreen:\n{}\nraw:\n{}",
        session.text_grid().join("\n"),
        String::from_utf8_lossy(session.recent_output()),
    );
    // Emacs lock files are symlinks whose target does not exist on disk; use
    // symlink_metadata rather than Path::exists.
    let lock_existed_before_abort = std::fs::symlink_metadata(&lock_file).is_ok();

    session.clear_recent_output();
    session.send(b"\x07");
    assert_file_absent_during_soak(
        &stopped,
        &mut session,
        &format!("{name} must not stop on the 1st C-g"),
    );

    session.send(b"\x07");
    assert!(
        wait_for_file(&stopped, &mut session, Duration::from_secs(10)),
        "{name} did not stop with SIGTSTP on 2nd C-g\nraw:\n{}",
        String::from_utf8_lossy(session.recent_output()),
    );
    let stop_signal: i32 = std::fs::read_to_string(&stopped)
        .expect("read stop signal")
        .trim()
        .parse()
        .expect("parse stop signal");

    session.clear_recent_output();
    std::fs::write(&resume, "go\n").expect("signal SIGCONT");
    assert!(
        session.wait_for_raw_output(b"Auto-save? (y or n) ", Duration::from_secs(10)),
        "{name} missing Auto-save prompt"
    );
    // Answer "n" to Auto-save, then "y" to Abort: GNU emacs_abort ->
    // terminate_due_to_signal(SIGABRT, 40) -> shut_down_emacs STILL auto-saves
    // modified buffers, unlocks lock files, suppresses kill-emacs-hook and
    // auto-save-hook, and writes "Fatal error 6: Aborted".
    session.send(b"n\n");
    assert!(
        session.wait_for_raw_output(b"Abort (and dump core)? (y or n) ", Duration::from_secs(10)),
        "{name} missing Abort prompt"
    );
    let autosave_existed_before_abort = autosave_file.exists();
    session.send(b"y\n");

    assert_eq!(
        session.run_to_completion(Duration::from_secs(15)),
        TuiProcessOutcome::Exited,
        "{name} job-control parent did not exit after Abort=y"
    );
    let child_status = std::fs::read_to_string(&status).expect("read abort status");
    let lock_exists_after_abort = std::fs::symlink_metadata(&lock_file).is_ok();
    let autosave_contents = std::fs::read_to_string(&autosave_file).ok();
    let kill_hook_ran = kill_hook_marker.exists();
    let auto_save_hook_ran = auto_save_hook_marker.exists();
    let saw_fatal_error_line = session
        .recent_output()
        .windows(b"Fatal error 6: Aborted".len())
        .any(|w| w == b"Fatal error 6: Aborted");
    AbortObservation {
        stop_signal,
        child_status,
        lock_existed_before_abort,
        lock_exists_after_abort,
        autosave_existed_before_abort,
        autosave_contents,
        kill_hook_ran,
        auto_save_hook_ran,
        saw_fatal_error_line,
    }
}

#[test]
fn controlling_tty_second_ctrl_g_suspends_autosaves_and_continues() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let gnu_obs = run_continue_case(&gnu, "GNU emergency escape continue");
    let neo_obs = run_continue_case(&neo, "Neo emergency escape continue");
    eprintln!("GNU continue: {gnu_obs:?}\nNeo continue: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        ContinueObservation {
            stop_signal: libc::SIGTSTP,
            saw_resume_before_sigcont: false,
            saw_resuming: true,
            saw_autosave_prompt: true,
            saw_autosave_done: true,
            saw_abort_prompt: true,
            saw_continuing: true,
            autosave_contents: "unsaved emergency escape line\n".to_string(),
            inside_state: "(t t)".to_string(),
            after_outcome: "(caught-quit quit)".to_string(),
            child_status: "exit:0".to_string(),
        },
        "GNU 31.1 oracle contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs emergency escape continue diverged from GNU 31.1"
    );
}

#[test]
fn controlling_tty_second_ctrl_g_abort_terminates_with_sigabrt() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let gnu_obs = run_abort_case(&gnu, "GNU emergency escape abort");
    let neo_obs = run_abort_case(&neo, "Neo emergency escape abort");
    eprintln!("GNU abort: {gnu_obs:?}\nNeo abort: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        AbortObservation {
            stop_signal: libc::SIGTSTP,
            child_status: format!("signal:{}", libc::SIGABRT),
            lock_existed_before_abort: true,
            lock_exists_after_abort: false,
            autosave_existed_before_abort: false,
            autosave_contents: Some("unsaved abort line\n".to_string()),
            kill_hook_ran: false,
            auto_save_hook_ran: false,
            saw_fatal_error_line: true,
        },
        "GNU 31.1 abort orderly shutdown contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs emergency escape abort diverged from GNU 31.1"
    );
}

#[derive(Debug, PartialEq, Eq)]
struct ModeStringsObservation {
    stop_signal: i32,
    reset_strings_ordered_before_te: bool,
    no_set_strings_before_sigcont: bool,
    set_strings_ordered_after_ti: bool,
    child_status: String,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn find_subslice_from(haystack: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    find_subslice(&haystack[start..], needle).map(|offset| start + offset)
}

fn run_mode_strings_case(program: &Path, name: &str) -> ModeStringsObservation {
    const TERM_KE: &[u8] = b"\x1b[?1l\x1b>";
    const TERM_VE: &[u8] = b"\x1b[?12l\x1b[?25h";
    const TERM_TE: &[u8] = b"\x1b[?1049l";
    const TERM_TI: &[u8] = b"\x1b[?1049h";
    const TERM_KS: &[u8] = b"\x1b[?1h\x1b=";
    const RESET_PAIR: &[u8] = b"<EE-RESET-2><EE-RESET-1>";
    const SET_PAIR: &[u8] = b"<EE-SET-2><EE-SET-1>";

    let dir = neomacs_tui_tests::TuiTempDirectory::new("tty-ee-modes-");
    let script = dir.path().join("probe.el");
    let ready = dir.path().join("ready");
    let stopped = dir.path().join("stopped");
    let resume = dir.path().join("resume");
    let status = dir.path().join("status");
    let done = dir.path().join("done");
    std::fs::write(&script, MODE_STRINGS_PROBE).expect("write mode-strings probe");

    let mut session = spawn_job_controlled_editor(
        program,
        name,
        dir.path(),
        &script,
        &stopped,
        &resume,
        &status,
        false,
    );
    assert!(
        wait_for_file(&ready, &mut session, Duration::from_secs(30)),
        "{name} did not enter inhibit-quit loop\nscreen:\n{}\nraw:\n{}",
        session.text_grid().join("\n"),
        String::from_utf8_lossy(session.recent_output()),
    );

    session.clear_recent_output();
    session.send(b"\x07");
    assert_file_absent_during_soak(
        &stopped,
        &mut session,
        &format!("{name} must not stop on the 1st C-g"),
    );

    session.send(b"\x07");
    assert!(
        wait_for_file(&stopped, &mut session, Duration::from_secs(10)),
        "{name} did not stop with SIGTSTP on 2nd C-g\nscreen:\n{}\nraw:\n{}",
        session.text_grid().join("\n"),
        String::from_utf8_lossy(session.recent_output()),
    );
    let stop_signal: i32 = std::fs::read_to_string(&stopped)
        .expect("read stop signal")
        .trim()
        .parse()
        .expect("parse stop signal");
    session.read(Duration::from_millis(100));
    let pre_suspend = session.recent_output().to_vec();
    let reset_strings_ordered_before_te = find_subslice(&pre_suspend, RESET_PAIR)
        .and_then(|pair| find_subslice_from(&pre_suspend, pair + RESET_PAIR.len(), TERM_KE))
        .and_then(|ke| find_subslice_from(&pre_suspend, ke + TERM_KE.len(), TERM_VE))
        .and_then(|ve| find_subslice_from(&pre_suspend, ve + TERM_VE.len(), TERM_TE))
        .is_some();
    let no_set_strings_before_sigcont = find_subslice(&pre_suspend, b"<EE-SET-2>").is_none()
        && find_subslice(&pre_suspend, b"<EE-SET-1>").is_none();

    session.clear_recent_output();
    std::fs::write(&resume, "go\n").expect("signal SIGCONT");
    assert!(
        session.wait_for_raw_output(b"Auto-save? (y or n) ", Duration::from_secs(10)),
        "{name} missing Auto-save prompt"
    );
    session.send(b"n\n");
    assert!(
        session.wait_for_raw_output(b"Abort (and dump core)? (y or n) ", Duration::from_secs(10)),
        "{name} missing Abort prompt"
    );
    session.send(b"n\n");
    assert!(
        session.wait_for_raw_output(b"Continuing...", Duration::from_secs(10)),
        "{name} missing Continuing..."
    );

    std::fs::write(&done, "done\n").expect("write done sentinel");
    assert_eq!(
        session.run_to_completion(Duration::from_secs(20)),
        TuiProcessOutcome::Exited,
        "{name} did not exit cleanly after Continuing..."
    );
    let post_resume = session.recent_output().to_vec();
    let set_strings_ordered_after_ti = find_subslice(&post_resume, b"Continuing...")
        .and_then(|cont| find_subslice_from(&post_resume, cont + b"Continuing...".len(), TERM_TI))
        .and_then(|ti| find_subslice_from(&post_resume, ti + TERM_TI.len(), TERM_KS))
        .and_then(|ks| find_subslice_from(&post_resume, ks + TERM_KS.len(), SET_PAIR))
        .is_some();
    let child_status = std::fs::read_to_string(&status).expect("read child status");

    ModeStringsObservation {
        stop_signal,
        reset_strings_ordered_before_te,
        no_set_strings_before_sigcont,
        set_strings_ordered_after_ti,
        child_status,
    }
}

#[test]
fn controlling_tty_second_ctrl_g_emits_tty_mode_reset_and_set_strings() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let gnu_obs = run_mode_strings_case(&gnu, "GNU emergency escape mode strings");
    let neo_obs = run_mode_strings_case(&neo, "Neo emergency escape mode strings");
    eprintln!("GNU mode strings: {gnu_obs:?}\nNeo mode strings: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        ModeStringsObservation {
            stop_signal: libc::SIGTSTP,
            reset_strings_ordered_before_te: true,
            no_set_strings_before_sigcont: true,
            set_strings_ordered_after_ti: true,
            child_status: "exit:0".to_string(),
        },
        "GNU 31.1 emergency escape tty-mode-reset/set-strings contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs emergency escape tty-mode-reset/set-strings diverged from GNU 31.1"
    );
}

const UNWIND_CLEANUP_S2_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(let* ((dir (getenv "EE_DIR"))
       (ready1 (expand-file-name "ready1" dir))
       (in-cleanup (expand-file-name "in-cleanup" dir))
       (saw-second (expand-file-name "saw-second" dir))
       (done (expand-file-name "done" dir))
       (after (expand-file-name "after" dir))
       (write-atomic
        (lambda (path form)
          (let ((tmp (concat path ".tmp")))
            (with-temp-file tmp
              (prin1 form (current-buffer)))
            (rename-file tmp path t)))))
  (let ((inhibit-quit t)
        (cleanup-qf-before 'unset)
        (cleanup-qf-after 'unset))
    (unwind-protect
        (progn
          (funcall write-atomic ready1 'ready1)
          (while (not quit-flag)
            (sleep-for 0.02)))
      ;; Inside unwind-protect cleanup: GNU `unbind_to` (`eval.c:3942-3944`)
      ;; saved the 1st C-g (`Vquit_flag`) aside and cleared `Vquit_flag = Qnil`.
      ;; A new C-g landing here must count as 1 (NOT 2 -> NO SIGTSTP escape),
      ;; and only a 3rd C-g (2nd inside cleanup) triggers SIGTSTP escape.
      (setq cleanup-qf-before (and quit-flag t))
      (funcall write-atomic in-cleanup cleanup-qf-before)
      (while (not quit-flag)
        (sleep-for 0.02))
      (setq cleanup-qf-after (and quit-flag t))
      (funcall write-atomic saw-second cleanup-qf-after)
      (while (not (file-exists-p done))
        (sleep-for 0.02)))
    (funcall write-atomic after (list cleanup-qf-before cleanup-qf-after (and quit-flag t)))
    (setq quit-flag nil))
  (kill-emacs 0))
"#;

#[derive(Debug, PartialEq, Eq)]
struct UnwindCleanupS2Observation {
    cleanup_qf_before: String,
    cleanup_qf_after_second_cg: String,
    no_escape_on_second_cg: bool,
    stop_signal_on_third_cg: i32,
    after_result: String,
    child_status: String,
}

fn run_unwind_cleanup_s2_case(program: &Path, name: &str) -> UnwindCleanupS2Observation {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let probe = dir.join("probe.el");
    let ready1 = dir.join("ready1");
    let in_cleanup = dir.join("in-cleanup");
    let saw_second = dir.join("saw-second");
    let done = dir.join("done");
    let after = dir.join("after");
    let stopped = dir.join("stopped");
    let resume = dir.join("resume");
    let status = dir.join("status");
    std::fs::write(&probe, UNWIND_CLEANUP_S2_PROBE).expect("write probe");

    let mut session = spawn_job_controlled_editor(
        program, name, dir, &probe, &stopped, &resume, &status, false,
    );
    assert!(
        wait_for_file(&ready1, &mut session, Duration::from_secs(20)),
        "{name} never entered inhibit-quit body"
    );

    // 1st C-g: sets quit-flag in body, exiting body into unwind-protect cleanup.
    session.send(b"\x07");
    assert!(
        wait_for_file(&in_cleanup, &mut session, Duration::from_secs(10)),
        "{name} never entered unwind-protect cleanup after 1st C-g"
    );
    let cleanup_qf_before = std::fs::read_to_string(&in_cleanup).expect("read in-cleanup");

    // 2nd C-g (1st inside cleanup while outer press is suspended): MUST count as
    // 1 (setting quit-flag = t inside cleanup) and MUST NOT trigger SIGTSTP.
    session.send(b"\x07");
    assert!(
        wait_for_file(&saw_second, &mut session, Duration::from_secs(10)),
        "{name} cleanup did not observe quit-flag = t after 2nd C-g"
    );
    let cleanup_qf_after_second_cg = std::fs::read_to_string(&saw_second).expect("read saw-second");
    assert_file_absent_during_soak(
        &stopped,
        &mut session,
        &format!(
            "{name} triggered emergency escape on 1st C-g inside unwind-protect cleanup (S2 double-count)"
        ),
    );
    let no_escape_on_second_cg = !stopped.exists();

    // 3rd C-g (2nd inside cleanup, with quit-flag already t): MUST trigger SIGTSTP.
    session.send(b"\x07");
    assert!(
        wait_for_file(&stopped, &mut session, Duration::from_secs(10)),
        "{name} did not stop with SIGTSTP on 2nd C-g inside cleanup"
    );
    let stop_signal_on_third_cg: i32 = std::fs::read_to_string(&stopped)
        .expect("read stopped")
        .trim()
        .parse()
        .expect("parse stop signal");

    session.clear_recent_output();
    std::fs::write(&resume, "go\n").expect("signal SIGCONT");
    assert!(
        session.wait_for_raw_output(b"Auto-save? (y or n) ", Duration::from_secs(10)),
        "{name} missing Auto-save prompt"
    );
    session.send(b"n\n");
    assert!(
        session.wait_for_raw_output(b"Abort (and dump core)? (y or n) ", Duration::from_secs(10)),
        "{name} missing Abort prompt"
    );
    session.send(b"n\n");
    assert!(
        session.wait_for_raw_output(b"Continuing...", Duration::from_secs(10)),
        "{name} missing Continuing..."
    );

    std::fs::write(&done, "done\n").expect("write done");
    assert_eq!(
        session.run_to_completion(Duration::from_secs(20)),
        TuiProcessOutcome::Exited,
        "{name} did not exit cleanly"
    );
    let after_result = std::fs::read_to_string(&after).expect("read after");
    let child_status = std::fs::read_to_string(&status).expect("read status");
    UnwindCleanupS2Observation {
        cleanup_qf_before,
        cleanup_qf_after_second_cg,
        no_escape_on_second_cg,
        stop_signal_on_third_cg,
        after_result,
        child_status,
    }
}

/// #18052 S2: a new C-g landing during an `unwind-protect` cleanup whose outer
/// C-g was suspended by `unbind_to` counts as 1 (NOT 2), so it does NOT trigger
/// controlling-TTY emergency escape until a 2nd C-g lands inside that cleanup.
#[test]
fn controlling_tty_ctrl_g_during_unwind_cleanup_counts_as_one_like_gnu() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let gnu_obs = run_unwind_cleanup_s2_case(&gnu, "GNU unwind-cleanup S2");
    let neo_obs = run_unwind_cleanup_s2_case(&neo, "Neo unwind-cleanup S2");
    eprintln!("GNU S2: {gnu_obs:?}\nNeo S2: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        UnwindCleanupS2Observation {
            cleanup_qf_before: "nil".to_string(),
            cleanup_qf_after_second_cg: "t".to_string(),
            no_escape_on_second_cg: true,
            stop_signal_on_third_cg: libc::SIGTSTP,
            after_result: "(nil t t)".to_string(),
            child_status: "exit:0".to_string(),
        },
        "GNU 31.1 unwind-cleanup C-g counting contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs unwind-cleanup C-g counting diverged from GNU 31.1"
    );
}

const REJECTED_MENU_C1_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(let* ((dir (getenv "EE_DIR"))
       (ready (expand-file-name "ready" dir))
       (menu-done (expand-file-name "menu-done" dir))
       (done (expand-file-name "done" dir))
       (after (expand-file-name "after" dir))
       (menu (make-sparse-keymap "TestMenu"))
       (write-atomic
        (lambda (path form)
          (let ((tmp (concat path ".tmp")))
            (with-temp-file tmp
              (prin1 form (current-buffer)))
            (rename-file tmp path t)))))
  (define-key menu [choose] '("Choose" . ignore))
  (define-key global-map [down-mouse-3] menu)
  (let ((inhibit-quit t))
    (funcall write-atomic ready 'ready)
    (while (not quit-flag)
      (sleep-for 0.02))
    (setq unread-command-events
          (list (list 'down-mouse-3 (list (selected-window) 1 '(0 . 0) 0))))
    ;; GNU `read_key_sequence_vs` (`keyboard.c:11947-11955`) runs
    ;; `Vquit_flag = Qt; maybe_quit ();` on menu rejection (`i == -1`).
    ;; Under `inhibit-quit = t`, GNU's `make_event_array(-1, ...)` then signals
    ;; `(wrong-type-argument wholenump -1)`, so wrap in `condition-case` to
    ;; inspect `quit-flag` and verify no TTY emergency escape fired.
    (condition-case nil
        (read-key-sequence nil)
      (error nil))
    (funcall write-atomic menu-done (and quit-flag t))
    (while (not (file-exists-p done))
      (sleep-for 0.02))
    (funcall write-atomic after (and quit-flag t))
    (setq quit-flag nil))
  (kill-emacs 0))
"#;

#[derive(Debug, PartialEq, Eq)]
struct RejectedMenuC1Observation {
    menu_done: String,
    no_escape_after_rejected_menu: bool,
    stop_signal_on_second_cg: i32,
    after_result: String,
    child_status: String,
}

fn run_rejected_menu_c1_case(program: &Path, name: &str) -> RejectedMenuC1Observation {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let probe = dir.join("probe.el");
    let ready = dir.join("ready");
    let menu_done = dir.join("menu-done");
    let done = dir.join("done");
    let after = dir.join("after");
    let stopped = dir.join("stopped");
    let resume = dir.join("resume");
    let status = dir.join("status");
    std::fs::write(&probe, REJECTED_MENU_C1_PROBE).expect("write probe");

    let mut session = spawn_job_controlled_editor(
        program, name, dir, &probe, &stopped, &resume, &status, false,
    );
    assert!(
        wait_for_file(&ready, &mut session, Duration::from_secs(20)),
        "{name} never entered inhibit-quit body"
    );

    // 1st C-g under inhibit-quit = t: opens the queued TTY menu next.
    session.send(b"\x07");
    assert!(
        session.wait_for_raw_output(b"TestMenu", Duration::from_secs(10)),
        "{name} never displayed TTY menu after 1st C-g"
    );

    // Dismiss the TTY menu with ESC ESC ESC (`keyboard-escape-quit` ->
    // `tty-menu-exit`): GNU executes `Vquit_flag = Qt; maybe_quit ();`
    // (`keyboard.c:11947-11951`). Because this overwrites the pending 1st C-g
    // (not a 2nd C-g), controlling-TTY emergency escape MUST NOT fire.
    session.send(b"\x1b\x1b\x1b");
    assert!(
        wait_for_file(&menu_done, &mut session, Duration::from_secs(10)),
        "{name} never returned from rejected TTY menu read-key-sequence"
    );
    let menu_done_text = std::fs::read_to_string(&menu_done).expect("read menu-done");
    assert_file_absent_during_soak(
        &stopped,
        &mut session,
        &format!("{name} triggered spurious emergency escape on rejected menu after 1st C-g"),
    );
    let no_escape_after_rejected_menu = !stopped.exists();

    // A genuine 2nd C-g afterwards MUST trigger SIGTSTP emergency escape.
    session.send(b"\x07");
    assert!(
        wait_for_file(&stopped, &mut session, Duration::from_secs(10)),
        "{name} did not stop with SIGTSTP on genuine 2nd C-g after rejected menu"
    );
    let stop_signal_on_second_cg: i32 = std::fs::read_to_string(&stopped)
        .expect("read stopped")
        .trim()
        .parse()
        .expect("parse stop signal");

    session.clear_recent_output();
    std::fs::write(&resume, "go\n").expect("signal SIGCONT");
    assert!(
        session.wait_for_raw_output(b"Auto-save? (y or n) ", Duration::from_secs(10)),
        "{name} missing Auto-save prompt"
    );
    session.send(b"n\n");
    assert!(
        session.wait_for_raw_output(b"Abort (and dump core)? (y or n) ", Duration::from_secs(10)),
        "{name} missing Abort prompt"
    );
    session.send(b"n\n");
    assert!(
        session.wait_for_raw_output(b"Continuing...", Duration::from_secs(10)),
        "{name} missing Continuing..."
    );

    std::fs::write(&done, "done\n").expect("write done");
    assert_eq!(
        session.run_to_completion(Duration::from_secs(20)),
        TuiProcessOutcome::Exited,
        "{name} did not exit cleanly"
    );
    let after_result = std::fs::read_to_string(&after).expect("read after");
    let child_status = std::fs::read_to_string(&status).expect("read status");
    RejectedMenuC1Observation {
        menu_done: menu_done_text,
        no_escape_after_rejected_menu,
        stop_signal_on_second_cg,
        after_result,
        child_status,
    }
}

/// #18052 r5 Finding C: on a controlling TTY under `inhibit-quit = t`, 1st C-g
/// followed by a rejected TTY menu (`Vquit_flag = Qt; maybe_quit ()`) overwrites
/// the pending press and MUST NOT trigger controlling-TTY emergency escape
/// (matching attested GNU 31.1), while a subsequent genuine 2nd C-g DOES escape.
#[test]
fn controlling_tty_cg_then_rejected_menu_under_inhibit_quit_does_not_escape_like_gnu() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let gnu_obs = run_rejected_menu_c1_case(&gnu, "GNU rejected-menu C1");
    let neo_obs = run_rejected_menu_c1_case(&neo, "Neo rejected-menu C1");
    eprintln!("GNU C1: {gnu_obs:?}\nNeo C1: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        RejectedMenuC1Observation {
            menu_done: "t".to_string(),
            no_escape_after_rejected_menu: true,
            stop_signal_on_second_cg: libc::SIGTSTP,
            after_result: "t".to_string(),
            child_status: "exit:0".to_string(),
        },
        "GNU 31.1 rejected-menu under inhibit-quit contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs rejected-menu under inhibit-quit diverged from GNU 31.1"
    );
}

const REGEX_AND_TIMER_F1_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(let* ((dir (getenv "EE_DIR"))
       (ready (expand-file-name "ready" dir))
       (result (expand-file-name "result" dir))
       (write-atomic
        (lambda (path form)
          (let ((tmp (concat path ".tmp")))
            (with-temp-file tmp
              (prin1 form (current-buffer)))
            (rename-file tmp path t))))
       (timer-res 'unset))
  (let ((inhibit-quit t))
    (funcall write-atomic ready 'ready)
    ;; Wait for real C-g on the controlling TTY under inhibit-quit = t.
    (while (not quit-flag)
      (sleep-for 0.02))
    ;; Same-command backtracking string-match & re-search-forward (GNU regex-emacs.c:5236).
    (let* ((sm (string-match "\\(?:a\\|b\\)*c" "ababc"))
           (rs (with-temp-buffer
                 (insert "xxababc")
                 (goto-char (point-min))
                 (re-search-forward "\\(?:a\\|b\\)*c" nil t))))
      ;; Timer variant: GNU runs timers with inhibit-quit bound to t.
      (run-at-time 0.01 nil
                   (lambda ()
                     (setq timer-res
                           (list (string-match "\\(?:a\\|b\\)*c" "ababc")
                                 (with-temp-buffer
                                   (insert "yyababc")
                                   (goto-char (point-min))
                                   (re-search-forward "\\(?:a\\|b\\)*c" nil t))))))
      (while (eq timer-res 'unset)
        (sleep-for 0.02))
      (funcall write-atomic result (list sm rs timer-res (and quit-flag t))))
    (setq quit-flag nil))
  (kill-emacs 0))
"#;

/// #18052 r6 BLOCKER F1 (attested GNU 31.1 PTY TUI oracle): a real `C-g` under
/// `inhibit-quit = t` MUST NOT cause backtracking `string-match` or
/// `re-search-forward` (neither in the same command nor inside a timer) to
/// abort and return `nil`, matching attested GNU Emacs 31.1 identically.
#[test]
fn controlling_tty_cg_under_inhibit_quit_does_not_abort_regex_or_timer_search_like_gnu() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let run_case = |program: &Path, name: &str| -> (String, String) {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let probe = dir.join("probe.el");
        let ready = dir.join("ready");
        let result = dir.join("result");
        let stopped = dir.join("stopped");
        let resume = dir.join("resume");
        let status = dir.join("status");
        std::fs::write(&probe, REGEX_AND_TIMER_F1_PROBE).expect("write probe");

        let mut session = spawn_job_controlled_editor(
            program, name, dir, &probe, &stopped, &resume, &status, false,
        );
        assert!(
            wait_for_file(&ready, &mut session, Duration::from_secs(20)),
            "{name} never entered inhibit-quit body"
        );
        session.send(b"\x07");
        assert!(
            wait_for_file(&result, &mut session, Duration::from_secs(20)),
            "{name} never wrote F1 regex/timer result"
        );
        assert_eq!(
            session.run_to_completion(Duration::from_secs(20)),
            TuiProcessOutcome::Exited,
            "{name} did not exit cleanly"
        );
        (
            std::fs::read_to_string(&result).expect("read result"),
            std::fs::read_to_string(&status).expect("read status"),
        )
    };

    let gnu_obs = run_case(&gnu, "GNU F1 regex+timer");
    let neo_obs = run_case(&neo, "Neo F1 regex+timer");
    eprintln!("GNU F1: {gnu_obs:?}\nNeo F1: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        ("(0 8 (0 8) t)".to_string(), "exit:0".to_string()),
        "GNU 31.1 regex/timer search under inhibit-quit + C-g contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs regex/timer search under inhibit-quit + C-g diverged from GNU 31.1"
    );
}

const UNWIND_READ_EVENT_F2A_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(let* ((dir (getenv "EE_DIR"))
       (ready (expand-file-name "ready" dir))
       (in-cleanup (expand-file-name "in-cleanup" dir))
       (got-event (expand-file-name "got-event" dir))
       (result (expand-file-name "result" dir))
       (write-atomic
        (lambda (path form)
          (let ((tmp (concat path ".tmp")))
            (with-temp-file tmp
              (prin1 form (current-buffer)))
            (rename-file tmp path t))))
       (pending-in-cleanup 'unset)
       (ev 'unset))
  (let ((inhibit-quit t))
    (funcall write-atomic ready 'ready)
    ;; Wait for real 1st C-g under inhibit-quit = t.
    (while (not quit-flag)
      (sleep-for 0.02))
    ;; GNU `unbind_to` clears `Vquit_flag = nil` during cleanup so `input-pending-p`
    ;; is nil and `(read-event)` waits for real key input instead of returning 7,
    ;; then restores `Vquit_flag = t` on normal exit.
    (unwind-protect nil
      (setq pending-in-cleanup (input-pending-p))
      (funcall write-atomic in-cleanup pending-in-cleanup)
      (setq ev (read-event))
      (funcall write-atomic got-event ev))
    (funcall write-atomic result (list pending-in-cleanup ev (and quit-flag t)))
    (setq quit-flag nil))
  (kill-emacs 0))
"#;

/// #18052 r6 Finding F2a/F2d (attested GNU 31.1 PTY TUI oracle):
/// `(let ((inhibit-quit t)) <C-g> (unwind-protect nil (read-event)))` MUST see
/// `(input-pending-p) == nil` inside cleanup, wait for a real key (`?x` -> 120)
/// instead of returning `7`, and leave `quit-flag == t` after the form,
/// matching attested GNU Emacs 31.1 identically.
#[test]
fn controlling_tty_cg_then_unwind_cleanup_read_event_waits_like_gnu() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let run_case = |program: &Path, name: &str| -> (bool, String, String) {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let probe = dir.join("probe.el");
        let ready = dir.join("ready");
        let in_cleanup = dir.join("in-cleanup");
        let got_event = dir.join("got-event");
        let result = dir.join("result");
        let stopped = dir.join("stopped");
        let resume = dir.join("resume");
        let status = dir.join("status");
        std::fs::write(&probe, UNWIND_READ_EVENT_F2A_PROBE).expect("write probe");

        let mut session = spawn_job_controlled_editor(
            program, name, dir, &probe, &stopped, &resume, &status, false,
        );
        assert!(
            wait_for_file(&ready, &mut session, Duration::from_secs(20)),
            "{name} never entered inhibit-quit body"
        );
        session.send(b"\x07");
        assert!(
            wait_for_file(&in_cleanup, &mut session, Duration::from_secs(10)),
            "{name} never entered unwind-protect cleanup"
        );
        // Verify `(read-event)` is actually waiting (does NOT return 7 immediately).
        assert_file_absent_during_soak(
            &got_event,
            &mut session,
            &format!("{name} read-event returned prematurely instead of waiting in unwind cleanup"),
        );
        let waited_for_key = !got_event.exists();
        // Now send real key 'x' (120) and verify cleanup finishes and quit-flag == t after.
        session.send(b"x");
        assert!(
            wait_for_file(&result, &mut session, Duration::from_secs(10)),
            "{name} never finished after sending key 'x'"
        );
        assert_eq!(
            session.run_to_completion(Duration::from_secs(20)),
            TuiProcessOutcome::Exited,
            "{name} did not exit cleanly"
        );
        (
            waited_for_key,
            std::fs::read_to_string(&result).expect("read result"),
            std::fs::read_to_string(&status).expect("read status"),
        )
    };

    let gnu_obs = run_case(&gnu, "GNU F2a unwind-read-event");
    let neo_obs = run_case(&neo, "Neo F2a unwind-read-event");
    eprintln!("GNU F2a: {gnu_obs:?}\nNeo F2a: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        (true, "(nil 120 t)".to_string(), "exit:0".to_string()),
        "GNU 31.1 unwind-protect cleanup read-event contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs unwind-protect cleanup read-event diverged from GNU 31.1"
    );
}

const OUTER_LET_INNER_CG_R1_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(let* ((dir (getenv "EE_DIR"))
       (ready1 (expand-file-name "ready1" dir))
       (ready-a (expand-file-name "ready-a" dir))
       (ready-b (expand-file-name "ready-b" dir))
       (ready-c (expand-file-name "ready-c" dir))
       (result (expand-file-name "result" dir))
       (write-atomic
        (lambda (path form)
          (let ((tmp (concat path ".tmp")))
            (with-temp-file tmp
              (prin1 form (current-buffer)))
            (rename-file tmp path t))))
       (inner-a 'unset)
       (after-a 'unset)
       (inner-b 'unset)
       (cleanup-b-in 'unset)
       (cleanup-b-out 'unset)
       (after-b 'unset)
       (inner-c 'unset)
       (cleanup-c 'unset)
       (caught-c 'unset)
       (after-c 'unset)
       (post-quit 'unset))
  ;; Start and join a worker thread first so Neomacs admits threads and routes
  ;; `(let ((quit-flag nil)) ...)` through `specbind_owner` / `QuitSuspensionStack`.
  (thread-join (make-thread (lambda () 'admitted)))
  (let ((inhibit-quit t))
    (funcall write-atomic ready1 'ready)
    ;; Wait for real controlling-TTY press #1 under inhibit-quit = t.
    (while (not quit-flag)
      (sleep-for 0.02))
    ;; (A) Normal exit out of `(let ((quit-flag nil)) <C-g>)`.
    (let ((quit-flag nil))
      (funcall write-atomic ready-a 'ready)
      (while (not quit-flag)
        (sleep-for 0.02))
      (setq inner-a (and quit-flag t)))
    (setq after-a (and quit-flag t))
    ;; (B) Non-local `throw` exit out of byte-compiled
    ;; `(unwind-protect (let ((quit-flag nil)) (unwind-protect ...)))`:
    ;; a single `unbind_to` runs inner cleanup before `let` unbinds (sees nil),
    ;; unbinds `let` (re-exposing press #1 via additive `QuitSuspensionStack`),
    ;; and runs outer cleanup after `let` unbinds (sees t, matching GNU 31.1).
    (let ((b-res
           (funcall
            (byte-compile
             (lambda (wa rb)
               (let ((ib 'unset) (cin 'unset) (cout 'unset))
                 (catch 'r1-tag
                   (unwind-protect
                       (let ((quit-flag nil))
                         (unwind-protect
                             (progn
                               (funcall wa rb 'ready)
                               (while (not quit-flag)
                                 (sleep-for 0.02))
                               (setq ib (and quit-flag t))
                               (throw 'r1-tag 'thrown))
                           (setq cin (and quit-flag t))))
                     (setq cout (and quit-flag t))))
                 (list ib cin cout))))
            write-atomic ready-b)))
      (setq inner-b (nth 0 b-res)
            cleanup-b-in (nth 1 b-res)
            cleanup-b-out (nth 2 b-res)))
    (setq after-b (and quit-flag t))
    ;; (C) Non-local `signal` exit out of `(let ((quit-flag nil)) <C-g>)`.
    (condition-case err
        (let ((quit-flag nil))
          (unwind-protect
              (progn
                (funcall write-atomic ready-c 'ready)
                (while (not quit-flag)
                  (sleep-for 0.02))
                (setq inner-c (and quit-flag t))
                (signal 'user-error '("r1-boom")))
            (setq cleanup-c (and quit-flag t))))
      (user-error (setq caught-c (car err))))
    (setq after-c (and quit-flag t))
    ;; Verify press #1 is still genuinely armed as a `quit` signal once
    ;; `inhibit-quit` is cleared.
    (setq post-quit
          (condition-case nil
              (let ((inhibit-quit nil))
                (eval '(+ 1 1))
                'no-quit)
            (quit 'quitted)))
    (funcall write-atomic result
             (list inner-a after-a
                   inner-b cleanup-b-in cleanup-b-out after-b
                   inner-c cleanup-c caught-c after-c
                   post-quit))
    (setq quit-flag nil))
  (kill-emacs 0))
"#;

/// #18052 r7 BLOCKER R1 (attested GNU 31.1 PTY TUI oracle):
/// Under `inhibit-quit = t` after controlling-TTY press #1 (with threads
/// admitted so `quit-flag` uses `specbind_owner`), normal, `throw`, and
/// `signal` exits out of `(let ((quit-flag nil)) <C-g>)` MUST preserve press
/// #1 (`quit-flag == t` after every exit, outer cleanup seeing restored `t`
/// while inner cleanup sees `nil`, and real `quit` signal when `inhibit-quit`
/// clears), matching attested GNU Emacs 31.1 identically.
#[test]
fn controlling_tty_cg_outer_let_plus_inner_cg_normal_throw_signal_like_gnu() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let run_case = |program: &Path, name: &str| -> (String, String) {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let probe = dir.join("probe.el");
        let ready1 = dir.join("ready1");
        let ready_a = dir.join("ready-a");
        let ready_b = dir.join("ready-b");
        let ready_c = dir.join("ready-c");
        let result = dir.join("result");
        let stopped = dir.join("stopped");
        let resume = dir.join("resume");
        let status = dir.join("status");
        std::fs::write(&probe, OUTER_LET_INNER_CG_R1_PROBE).expect("write probe");

        let mut session = spawn_job_controlled_editor(
            program, name, dir, &probe, &stopped, &resume, &status, false,
        );
        for (marker, label) in [
            (&ready1, "press #1"),
            (&ready_a, "inner normal exit"),
            (&ready_b, "inner throw exit"),
            (&ready_c, "inner signal exit"),
        ] {
            assert!(
                wait_for_file(marker, &mut session, Duration::from_secs(20)),
                "{name} never reached {label}"
            );
            session.send(b"\x07");
        }
        assert!(
            wait_for_file(&result, &mut session, Duration::from_secs(20)),
            "{name} never wrote R1 result"
        );
        assert_eq!(
            session.run_to_completion(Duration::from_secs(20)),
            TuiProcessOutcome::Exited,
            "{name} did not exit cleanly"
        );
        (
            std::fs::read_to_string(&result).expect("read result"),
            std::fs::read_to_string(&status).expect("read status"),
        )
    };

    let gnu_obs = run_case(&gnu, "GNU R1 outer-let+inner-cg");
    let neo_obs = run_case(&neo, "Neo R1 outer-let+inner-cg");
    eprintln!("GNU R1: {gnu_obs:?}\nNeo R1: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        (
            "(t t t nil t t t nil user-error t quitted)".to_string(),
            "exit:0".to_string(),
        ),
        "GNU 31.1 outer-let + inner C-g normal/throw/signal contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs outer-let + inner C-g normal/throw/signal diverged from GNU 31.1"
    );
}

const REGEX_EMERGENCY_ESCAPE_R2_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t)
(let* ((dir (getenv "EE_DIR"))
       (ready0 (expand-file-name "ready0" dir))
       (ready1 (expand-file-name "ready1" dir))
       (ready2 (expand-file-name "ready2" dir))
       (result (expand-file-name "result" dir))
       (write-atomic
        (lambda (path form)
          (let ((tmp (concat path ".tmp")))
            (with-temp-file tmp
              (prin1 form (current-buffer)))
            (rename-file tmp path t))))
       ;; Single backtracking `string-match` taking ~2.0s on GNU 31.1 and ~1.7s
       ;; on Neomacs (ZERO `sleep-for` anywhere so the 1st C-g proves async SIGIO /
       ;; input-bridge delivery is armed and the 2nd C-g deterministically lands
       ;; while `string-match` is executing!).
       (pat "\\(\\(?:a\\|a\\)*\\)\\1x\\|.*c")
       (hay (concat (make-string 25 ?a) "c"))
       (started nil))
  (global-set-key
   "s"
   (lambda ()
     (interactive)
     (unless started
       (setq started t)
       (let ((m 'unset)
             (file-name-handler-alist nil))
         (let ((inhibit-quit t))
           ;; `make-directory-internal` is a single `mkdir(2)` syscall in GNU
           ;; `fileio.c:2562`: ZERO `unbind_to` (never clears `Vquit_flag`) and
           ;; ZERO `unrequest_sigio()` (never drops edge-triggered PTY `SIGIO`).
           (make-directory-internal ready1)
           ;; Pure spin (ZERO sleep-for): exiting proves async SIGIO / input-bridge
           ;; is already armed and delivering C-g.
           (while (not quit-flag)
             nil)
           (make-directory-internal ready2)
           (setq m (string-match pat hay))
           (funcall write-atomic result (list m (and quit-flag t)))
           (setq quit-flag nil))
         (kill-emacs 0)))))
  (add-hook 'emacs-startup-hook
            (lambda ()
              (run-at-time 0.02 nil (lambda () (make-directory-internal ready0))))))
"#;

/// #18052 r8 R2/N4 (attested GNU 31.1 PTY TUI oracle):
/// On a controlling TTY under `inhibit-quit = t`, triggering the 2nd-C-g
/// emergency escape (`SIGTSTP` -> `SIGCONT` -> `n` -> `n` -> `Continuing...`)
/// deterministically INSIDE a single ~2.0s backtracking `string-match` (zero
/// `sleep-for`!) MUST stop via `SIGTSTP` and complete the match returning `0`
/// (never aborting the regex to `nil`), matching attested GNU Emacs 31.1.
#[test]
fn controlling_tty_cg_emergency_escape_during_regex_under_inhibit_quit_completes_match_like_gnu() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let run_case = |program: &Path, name: &str, is_gnu: bool| -> (i32, String, String) {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let probe = dir.join("probe.el");
        let ready0 = dir.join("ready0");
        let ready1 = dir.join("ready1");
        let ready2 = dir.join("ready2");
        let result = dir.join("result");
        let stopped = dir.join("stopped");
        let resume = dir.join("resume");
        let status = dir.join("status");
        std::fs::write(&probe, REGEX_EMERGENCY_ESCAPE_R2_PROBE).expect("write probe");

        let mut session = spawn_job_controlled_editor(
            program, name, dir, &probe, &stopped, &resume, &status, false,
        );
        assert!(
            wait_for_file(&ready0, &mut session, Duration::from_secs(20)),
            "{name} never reached command loop"
        );
        session.send(b"s");
        assert!(
            wait_for_file(&ready1, &mut session, Duration::from_secs(20)),
            "{name} never entered inhibit-quit body"
        );
        session.send(b"\x07");
        assert!(
            wait_for_file(&ready2, &mut session, Duration::from_secs(20)),
            "{name} never entered single string-match"
        );
        // Brief pause so the single ~2.0s `string-match` is definitely executing
        // when the 2nd C-g lands (deterministic in-regex delivery, zero sleep-for).
        session.read(Duration::from_millis(50));
        session.send(b"\x07");
        assert!(
            wait_for_stopped_in_regex(&stopped, &mut session, Duration::from_secs(20), is_gnu),
            "{name} did not stop with SIGTSTP on 2nd C-g during regex"
        );
        let stop_sig: i32 = std::fs::read_to_string(&stopped)
            .expect("read stopped")
            .trim()
            .parse()
            .expect("parse stop signal");

        session.clear_recent_output();
        std::fs::write(&resume, "go\n").expect("signal SIGCONT");
        assert!(
            session.wait_for_raw_output(b"Auto-save? (y or n) ", Duration::from_secs(10)),
            "{name} missing Auto-save prompt"
        );
        session.send(b"n\n");
        assert!(
            session
                .wait_for_raw_output(b"Abort (and dump core)? (y or n) ", Duration::from_secs(10)),
            "{name} missing Abort prompt"
        );
        session.send(b"n\n");
        assert!(
            session.wait_for_raw_output(b"Continuing...", Duration::from_secs(10)),
            "{name} missing Continuing..."
        );

        assert!(
            wait_for_file(&result, &mut session, Duration::from_secs(20)),
            "{name} never wrote R2 result"
        );
        assert_eq!(
            session.run_to_completion(Duration::from_secs(20)),
            TuiProcessOutcome::Exited,
            "{name} did not exit cleanly"
        );
        (
            stop_sig,
            std::fs::read_to_string(&result).expect("read result"),
            std::fs::read_to_string(&status).expect("read status"),
        )
    };

    let gnu_obs = run_case(&gnu, "GNU R2 regex emergency escape", true);
    let neo_obs = run_case(&neo, "Neo R2 regex emergency escape", false);
    eprintln!("GNU R2: {gnu_obs:?}\nNeo R2: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        (libc::SIGTSTP, "(0 t)".to_string(), "exit:0".to_string(),),
        "GNU 31.1 emergency escape during regex under inhibit-quit contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs emergency escape during regex under inhibit-quit diverged from GNU 31.1"
    );
}

const RUNAWAY_REGEX_EMERGENCY_ESCAPE_R2_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t)
(let* ((dir (getenv "EE_DIR"))
       (ready0 (expand-file-name "ready0" dir))
       (ready1 (expand-file-name "ready1" dir))
       (ready2 (expand-file-name "ready2" dir))
       (pat "\\(\\(?:a\\|a\\)*\\)\\1x")
       (hay (make-string 60 ?a))
       (started nil))
  (global-set-key
   "s"
   (lambda ()
     (interactive)
     (unless started
       (setq started t)
       (let ((inhibit-quit t)
             (file-name-handler-alist nil))
         ;; `make-directory-internal` is a single `mkdir(2)` syscall in GNU
         ;; `fileio.c:2562`: ZERO `unbind_to` (never clears `Vquit_flag`) and
         ;; ZERO `unrequest_sigio()` (never drops edge-triggered PTY `SIGIO`).
         (make-directory-internal ready1)
         ;; Pure spin (ZERO sleep-for): exiting proves async SIGIO / input-bridge
         ;; is already armed and delivering C-g before entering runaway regex.
         (while (not quit-flag)
           nil)
         (make-directory-internal ready2)
         ;; Exponential non-terminating regex (2^60 steps without matching): the ONLY
         ;; way SIGTSTP + prompts can appear is if the 2nd C-g escapes the regex!
         (string-match pat hay))
       (kill-emacs 0))))
  (add-hook 'emacs-startup-hook
            (lambda ()
              (run-at-time 0.02 nil (lambda () (make-directory-internal ready0))))))
"#;

/// #18052 r8 R2 residual (attested GNU 31.1 PTY TUI oracle):
/// Even a NON-TERMINATING exponential `string-match` under `inhibit-quit = t`
/// on a controlling TTY MUST immediately stop with `SIGTSTP` and display the
/// GNU emergency-escape prompts (`Auto-save?` / `Abort (and dump core)?`) when
/// the 2nd `C-g` arrives (matching GNU `handle_interrupt` `keyboard.c:12615ff`).
#[test]
fn controlling_tty_cg_emergency_escape_escapes_runaway_regex_under_inhibit_quit_like_gnu() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let run_case = |program: &Path, name: &str, is_gnu: bool| -> (i32, bool, bool) {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let probe = dir.join("probe.el");
        let ready0 = dir.join("ready0");
        let ready1 = dir.join("ready1");
        let ready2 = dir.join("ready2");
        let stopped = dir.join("stopped");
        let resume = dir.join("resume");
        let status = dir.join("status");
        std::fs::write(&probe, RUNAWAY_REGEX_EMERGENCY_ESCAPE_R2_PROBE).expect("write probe");

        let mut session = spawn_job_controlled_editor(
            program, name, dir, &probe, &stopped, &resume, &status, false,
        );
        assert!(
            wait_for_file(&ready0, &mut session, Duration::from_secs(20)),
            "{name} never reached command loop"
        );
        session.send(b"s");
        assert!(
            wait_for_file(&ready1, &mut session, Duration::from_secs(20)),
            "{name} never entered inhibit-quit body"
        );
        session.send(b"\x07");
        assert!(
            wait_for_file(&ready2, &mut session, Duration::from_secs(20)),
            "{name} never entered runaway regex"
        );
        session.read(Duration::from_millis(50));
        session.send(b"\x07");
        assert!(
            wait_for_stopped_in_regex(&stopped, &mut session, Duration::from_secs(20), is_gnu),
            "{name} did not stop with SIGTSTP on 2nd C-g during runaway regex"
        );
        let stop_sig: i32 = std::fs::read_to_string(&stopped)
            .expect("read stopped")
            .trim()
            .parse()
            .expect("parse stop signal");

        session.clear_recent_output();
        std::fs::write(&resume, "go\n").expect("signal SIGCONT");
        let saw_autosave =
            session.wait_for_raw_output(b"Auto-save? (y or n) ", Duration::from_secs(10));
        session.send(b"n\n");
        let saw_abort = session
            .wait_for_raw_output(b"Abort (and dump core)? (y or n) ", Duration::from_secs(10));
        // Cleanly terminate the non-terminating probe without dumping core.
        drop(session);
        (stop_sig, saw_autosave, saw_abort)
    };

    let gnu_obs = run_case(&gnu, "GNU R2 runaway regex emergency escape", true);
    let neo_obs = run_case(&neo, "Neo R2 runaway regex emergency escape", false);
    eprintln!("GNU R2 runaway: {gnu_obs:?}\nNeo R2 runaway: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        (libc::SIGTSTP, true, true),
        "GNU 31.1 runaway regex emergency escape contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs runaway regex emergency escape diverged from GNU 31.1"
    );
}

const LIVE_INHIBIT_QUIT_R4_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(let* ((dir (getenv "EE_DIR"))
       (ready0 (expand-file-name "ready0" dir))
       (ready1 (expand-file-name "ready1" dir))
       (ready2 (expand-file-name "ready2" dir))
       (result (expand-file-name "result" dir))
       (write-atomic
        (lambda (path form)
          (let ((tmp (concat path ".tmp")))
            (with-temp-file tmp
              (prin1 form (current-buffer)))
            (rename-file tmp path t))))
       (r-in-buf-local 'unset)
       (r-buf-switch 'unset)
       (r-kill-local 'unset)
       (r-makunbound 'unset))
  ;; (1) Buffer-local `inhibit-quit = t` in a temp buffer MUST inhibit C-g
  ;; inside that buffer (keeping `string-match` alive) and MUST NOT leak after
  ;; switching back to the outer buffer where `inhibit-quit` is nil.
  (with-temp-buffer
    (setq-local inhibit-quit t)
    (funcall write-atomic ready0 'ready)
    (while (not quit-flag)
      (sleep-for 0.02))
    (setq r-in-buf-local
          (list (string-match "\\(?:a\\|b\\)*c" "ababc")
                (and quit-flag t)))
    (setq quit-flag nil))
  (setq r-buf-switch
        (condition-case nil
            (progn
              (funcall write-atomic ready1 'ready)
              (let ((i 0))
                (while (< i 500)
                  (setq i (1+ i))
                  (sleep-for 0.02)))
              'no-quit)
          (quit 'quitted)))
  ;; (2) `kill-local-variable 'inhibit-quit` MUST immediately re-enable quit.
  (with-temp-buffer
    (setq-local inhibit-quit t)
    (kill-local-variable 'inhibit-quit)
    (setq r-kill-local
          (condition-case nil
              (progn
                (funcall write-atomic ready2 'ready)
                (let ((i 0))
                  (while (< i 500)
                    (setq i (1+ i))
                    (sleep-for 0.02)))
                'no-quit)
            (quit 'quitted))))
  ;; (3) `makunbound 'inhibit-quit` signals built-in variable error in GNU 31.1
  ;; and leaves `inhibit-quit` bound and nil.
  (setq r-makunbound
        (condition-case err
            (progn
              (makunbound 'inhibit-quit)
              'unbound)
          (error (list (car err) (boundp 'inhibit-quit) inhibit-quit))))
  (funcall write-atomic result (list r-in-buf-local r-buf-switch r-kill-local r-makunbound))
  (kill-emacs 0))
"#;

/// #18052 r7 Finding R4 (attested GNU 31.1 PTY TUI oracle):
/// Live `inhibit-quit` lookup MUST observe buffer-local `setq-local inhibit-quit t`
/// inside the temp buffer, buffer switch back out of `(with-temp-buffer ...)`,
/// `(kill-local-variable 'inhibit-quit)`, and `(makunbound 'inhibit-quit)`
/// identically to attested GNU Emacs 31.1.
#[test]
fn controlling_tty_cg_live_inhibit_quit_buffer_local_kill_local_makunbound_like_gnu() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let run_case = |program: &Path, name: &str| -> (String, String) {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let probe = dir.join("probe.el");
        let ready0 = dir.join("ready0");
        let ready1 = dir.join("ready1");
        let ready2 = dir.join("ready2");
        let result = dir.join("result");
        let stopped = dir.join("stopped");
        let resume = dir.join("resume");
        let status = dir.join("status");
        std::fs::write(&probe, LIVE_INHIBIT_QUIT_R4_PROBE).expect("write probe");

        let mut session = spawn_job_controlled_editor(
            program, name, dir, &probe, &stopped, &resume, &status, false,
        );
        for (marker, label) in [
            (&ready0, "inside buffer-local inhibit-quit=t"),
            (&ready1, "after buffer-local switch"),
            (&ready2, "after kill-local-variable"),
        ] {
            assert!(
                wait_for_file(marker, &mut session, Duration::from_secs(20)),
                "{name} never reached {label}"
            );
            session.send(b"\x07");
        }
        assert!(
            wait_for_file(&result, &mut session, Duration::from_secs(20)),
            "{name} never wrote R4 result"
        );
        assert_eq!(
            session.run_to_completion(Duration::from_secs(20)),
            TuiProcessOutcome::Exited,
            "{name} did not exit cleanly"
        );
        (
            std::fs::read_to_string(&result).expect("read result"),
            std::fs::read_to_string(&status).expect("read status"),
        )
    };

    let gnu_obs = run_case(&gnu, "GNU R4 live inhibit-quit");
    let neo_obs = run_case(&neo, "Neo R4 live inhibit-quit");
    eprintln!("GNU R4: {gnu_obs:?}\nNeo R4: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        (
            "((0 t) quitted quitted (error t nil))".to_string(),
            "exit:0".to_string(),
        ),
        "GNU 31.1 live inhibit-quit buffer-local/kill-local/makunbound contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs live inhibit-quit buffer-local/kill-local/makunbound diverged from GNU 31.1"
    );
}

const BUFFER_LOCAL_LETLOCAL_UNBIND_R9_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(let* ((dir (getenv "EE_DIR"))
       (ready1 (expand-file-name "ready1" dir))
       (ready2 (expand-file-name "ready2" dir))
       (result (expand-file-name "result" dir))
       (write-atomic
        (lambda (path form)
          (let ((tmp (concat path ".tmp")))
            (with-temp-file tmp
              (insert (prin1-to-string form)))
            (rename-file tmp path t))))
       (a (generate-new-buffer " *r9-tty-a*"))
       (b (generate-new-buffer " *r9-tty-b*"))
       (r1 nil)
       (r2 nil))
  ;; Case 1: B has buffer-local inhibit-quit=t, A has local nil.
  ;; Exit `(let ((inhibit-quit t)) (set-buffer b))` -> A's LetLocal restores nil
  ;; while B is current; 1 C-g MUST leave B's inhibit-quit=t live so re-search-forward
  ;; completes and quit-flag stays t.
  (with-current-buffer a
    (make-local-variable 'inhibit-quit)
    (setq inhibit-quit nil))
  (with-current-buffer b
    (make-local-variable 'inhibit-quit)
    (setq inhibit-quit t)
    (insert "ababc"))
  (set-buffer a)
  (let ((inhibit-quit t))
    (set-buffer b))
  (funcall write-atomic ready1 'ready1)
  (while (not quit-flag)
    (sleep-for 0.02))
  (goto-char (point-min))
  (let ((pos (re-search-forward "\\(?:a\\|b\\)*c" nil t)))
    (setq r1 (list pos (and quit-flag t) inhibit-quit))
    (setq quit-flag nil))

  ;; Case 2 (mirror image): B has buffer-local inhibit-quit=nil, A has local t.
  ;; Exit `(let ((inhibit-quit nil)) (set-buffer b))` -> A's LetLocal restores t
  ;; while B is current; 1 C-g during runaway-capable re-search-forward MUST quit.
  (with-current-buffer a (setq inhibit-quit t))
  (with-current-buffer b
    (setq inhibit-quit nil)
    (erase-buffer)
    (insert (make-string 60 ?a)))
  (set-buffer a)
  (let ((inhibit-quit nil))
    (set-buffer b))
  (goto-char (point-min))
  (setq r2
        (condition-case nil
            (progn
              (funcall write-atomic ready2 'ready2)
              ;; Backreference pattern forces NFA backtracking (never DFA) in
              ;; both GNU 31.1 and Neomacs so the 1st C-g deterministically
              ;; lands mid-match and must abort immediately.
              (re-search-forward "\\(\\(?:a\\|a\\)*\\)\\1x" nil t)
              'finished)
          (quit 'quitted)))
  (setq quit-flag nil)
  (funcall write-atomic result (list r1 r2))
  (kill-emacs 0))
"#;

/// #18052 r9 Item 1 (attested GNU 31.1 PTY TUI oracle): non-current-buffer
/// `LetLocal` unbind (`finish_local_binding_restoration`) in buffer A while
/// buffer B is current MUST NOT leave `quit_pending()` stale in either
/// direction (B=t/A=nil finishes match + preserves `quit-flag=t`; mirror
/// B=nil/A=t interrupts a runaway regex on 1 `C-g`).
#[test]
fn controlling_tty_buffer_local_non_current_letlocal_unbind_matches_gnu() {
    let gnu = neomacs_tui_tests::oracle::gnu_oracle_program();
    let neo = neomacs_tui_tests::neomacs_binary();

    let run_case = |program: &Path, name: &str| -> (String, String) {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let probe = dir.join("probe.el");
        let ready1 = dir.join("ready1");
        let ready2 = dir.join("ready2");
        let result = dir.join("result");
        let stopped = dir.join("stopped");
        let resume = dir.join("resume");
        let status = dir.join("status");
        std::fs::write(&probe, BUFFER_LOCAL_LETLOCAL_UNBIND_R9_PROBE).expect("write probe");

        let mut session = spawn_job_controlled_editor(
            program, name, dir, &probe, &stopped, &resume, &status, false,
        );
        assert!(
            wait_for_file(&ready1, &mut session, Duration::from_secs(20)),
            "{name} never reached Case 1 ready1"
        );
        session.send(b"\x07");
        assert!(
            wait_for_file(&ready2, &mut session, Duration::from_secs(20)),
            "{name} never reached Case 2 ready2"
        );
        session.send(b"\x07");
        assert!(
            wait_for_file(&result, &mut session, Duration::from_secs(20)),
            "{name} never wrote r9 LetLocal result"
        );
        assert_eq!(
            session.run_to_completion(Duration::from_secs(20)),
            TuiProcessOutcome::Exited,
            "{name} did not exit cleanly"
        );
        (
            std::fs::read_to_string(&result).expect("read result"),
            std::fs::read_to_string(&status).expect("read status"),
        )
    };

    let gnu_obs = run_case(&gnu, "GNU r9 LetLocal unbind");
    let neo_obs = run_case(&neo, "Neo r9 LetLocal unbind");
    eprintln!("GNU r9 LetLocal: {gnu_obs:?}\nNeo r9 LetLocal: {neo_obs:?}");

    assert_eq!(
        gnu_obs,
        ("((6 t t) quitted)".to_string(), "exit:0".to_string()),
        "GNU 31.1 buffer-local non-current LetLocal unbind contract"
    );
    assert_eq!(
        neo_obs, gnu_obs,
        "Neomacs buffer-local non-current LetLocal unbind diverged from GNU 31.1"
    );
}
