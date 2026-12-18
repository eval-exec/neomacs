#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(unix)]
//! GNU oracle for issue #1057: `y-or-n-p` started from `jit-lock`
//! fontification during outer redisplay must paint its minibuffer prompt
//! before waiting for input, and then recover cleanly when answered (`y`) or
//! aborted (`C-g`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::support::{send_both, wait_for_both};
use neomacs_tui_tests::{
    TuiLaunch, TuiProcessOutcome, TuiSession, TuiTempDirectory, TuiTerminalConfig,
};

fn spawn_issue_1057_session(
    name: &str,
    program: PathBuf,
    extra_args: &[&str],
    home: &Path,
    init_file: &Path,
) -> TuiSession {
    let mut launch = TuiLaunch::new(program.as_os_str()).arg("-nw").arg("-Q");
    for arg in extra_args {
        launch = launch.arg(*arg);
    }
    launch = launch
        .arg("-l")
        .arg(init_file)
        .env("HOME", home)
        .env("TMPDIR", home);
    TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new("xterm-256color", 24, 80),
    )
}

fn write_repro_files(dir: &Path) -> PathBuf {
    let test_el = dir.join("test.el");
    std::fs::write(&test_el, "(defun x () 1)\n").expect("write test.el");
    let init_el = dir.join("init.el");
    let init_src = format!(
        r#";;; -*- lexical-binding: t; -*-
(defvar issue-1057-prompted nil)
(advice-add 'jit-lock-fontify-now :before
            (lambda (&rest _)
              (unless issue-1057-prompted
                (setq issue-1057-prompted t)
                (y-or-n-p "JIT-PROMPT "))))
(find-file {:?})
"#,
        test_el.to_string_lossy()
    );
    std::fs::write(&init_el, init_src).expect("write init.el");
    init_el
}

fn gnu_extra_args() -> &'static [&'static str] {
    &[
        "-no-comp-spawn",
        "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))",
    ]
}

fn spawn_pair(dir: &Path) -> (TuiSession, TuiSession) {
    let init_el = write_repro_files(dir);
    let gnu_home = dir.join("gnu-home");
    let neo_home = dir.join("neo-home");
    std::fs::create_dir_all(&gnu_home).expect("create gnu home");
    std::fs::create_dir_all(&neo_home).expect("create neo home");

    let gnu = spawn_issue_1057_session(
        "GNU",
        neomacs_tui_tests::oracle::gnu_oracle_program(),
        gnu_extra_args(),
        &gnu_home,
        &init_el,
    );
    let program = neomacs_tui_tests::neomacs_binary();
    assert!(
        program.exists(),
        "neomacs binary not found at {}",
        program.display()
    );
    let neo = spawn_issue_1057_session("Neomacs", program, &[], &neo_home, &init_el);
    (gnu, neo)
}

#[test]
fn y_or_n_p_from_jit_lock_paints_prompt_and_renders_buffer_after_y() {
    let scratch = TuiTempDirectory::new("neomacs-issue-1057-y-");
    let (mut gnu, mut neo) = spawn_pair(scratch.path());

    let prompt_visible = |grid: &[String]| {
        grid.last()
            .is_some_and(|row| row.contains("JIT-PROMPT (y or n)"))
    };
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(10), prompt_visible);
    for (label, session) in [("GNU", &gnu), ("Neomacs", &neo)] {
        let grid = session.text_grid();
        assert!(
            prompt_visible(&grid),
            "{label} failed to paint nested y-or-n-p prompt from jit-lock before input:\n{}",
            grid.join("\n")
        );
    }

    send_both(&mut gnu, &mut neo, "y");
    let settled = |grid: &[String]| {
        grid.iter().any(|row| row.contains("(defun x () 1)"))
            && !grid.last().is_some_and(|row| row.contains("JIT-PROMPT"))
    };
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(10), settled);
    for (label, session) in [("GNU", &gnu), ("Neomacs", &neo)] {
        let grid = session.text_grid();
        assert!(
            settled(&grid),
            "{label} did not settle to test.el after answering y:\n{}",
            grid.join("\n")
        );
    }

    send_both(&mut gnu, &mut neo, "C-x C-c");
    assert_eq!(
        gnu.run_to_completion(Duration::from_secs(10)),
        TuiProcessOutcome::Exited
    );
    assert_eq!(
        neo.run_to_completion(Duration::from_secs(10)),
        TuiProcessOutcome::Exited
    );
}

#[test]
fn y_or_n_p_from_jit_lock_paints_prompt_and_recovers_after_quit() {
    let scratch = TuiTempDirectory::new("neomacs-issue-1057-cg-");
    let (mut gnu, mut neo) = spawn_pair(scratch.path());

    let prompt_visible = |grid: &[String]| {
        grid.last()
            .is_some_and(|row| row.contains("JIT-PROMPT (y or n)"))
    };
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(10), prompt_visible);
    for (label, session) in [("GNU", &gnu), ("Neomacs", &neo)] {
        let grid = session.text_grid();
        assert!(
            prompt_visible(&grid),
            "{label} failed to paint nested y-or-n-p prompt from jit-lock before C-g:\n{}",
            grid.join("\n")
        );
    }

    send_both(&mut gnu, &mut neo, "C-g");
    let settled = |grid: &[String]| {
        grid.iter().any(|row| row.contains("(defun x () 1)"))
            && !grid.last().is_some_and(|row| row.contains("JIT-PROMPT"))
    };
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(10), settled);
    for (label, session) in [("GNU", &gnu), ("Neomacs", &neo)] {
        let grid = session.text_grid();
        assert!(
            settled(&grid),
            "{label} did not recover to test.el after C-g:\n{}",
            grid.join("\n")
        );
    }

    send_both(&mut gnu, &mut neo, "C-x C-c");
    assert_eq!(
        gnu.run_to_completion(Duration::from_secs(10)),
        TuiProcessOutcome::Exited
    );
    assert_eq!(
        neo.run_to_completion(Duration::from_secs(10)),
        TuiProcessOutcome::Exited
    );
}
