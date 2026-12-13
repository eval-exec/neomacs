#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Category word wrapping in a real test-owned terminal, including kinsoku.
#![cfg(unix)]

use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;
use neomacs_test_env::{CanonicalEnvironment, CanonicalPin, CanonicalProfile};
use std::{
    fs,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
#[path = "../src/tty_test_terminal.rs"]
mod tty_test_terminal;
use tty_test_terminal::TestTerminal;

const SUPPORT: &str = r#"
(defvar wrap623-counter 0)
(defun wrap623-row (text enabled &optional setup)
 (switch-to-buffer (get-buffer-create (format "*wrap623-%d*" (setq wrap623-counter (1+ wrap623-counter)))))
 (insert text)
 (set-category-table (copy-category-table))
 (setq-local word-wrap t truncate-lines nil truncate-partial-width-windows nil word-wrap-by-category enabled)
 (when setup (funcall setup))
 (goto-char 1)
 (set-window-start (selected-window) 1 t)
 (let ((noninteractive nil)) (redisplay t) (vertical-motion 1))
 (point))
"#;

#[test]
fn category_word_wrap_cjk_uses_the_real_terminal_row_edge() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = format!(
        r#"(progn {SUPPORT}
(let ((text (concat "supertag v0.4 " (make-string 60 ?提))))
 (list (window-body-width) (char-width ?提)
       (wrap623-row text nil) (wrap623-row text t)
       (wrap623-row text t (lambda () (modify-category-entry ?提 ?| nil t))))))"#
    );
    assert_interactive_parity(&form, expect_test::expect![["(24 2 15 19 15)"]]);
}

#[test]
fn category_word_wrap_custom_ascii_table_obeys_kinsoku() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = format!(
        r#"(progn {SUPPORT}
(let ((text (concat "supertag v0.4 " (make-string 60 ?x)))
      (closing (concat (make-string 23 ?x) "!" (make-string 20 ?x)))
      (opening (concat (make-string 22 ?x) "?" (make-string 20 ?x))))
 (list (wrap623-row text t)
       (wrap623-row text t (lambda () (modify-category-entry ?x ?|)))
       (wrap623-row closing t (lambda () (modify-category-entry ?x ?|) (modify-category-entry ?! ?|)))
       (wrap623-row closing t (lambda () (modify-category-entry ?x ?|) (modify-category-entry ?! ?|) (modify-category-entry ?! ?>)))
       (wrap623-row opening t (lambda () (modify-category-entry ?x ?|) (modify-category-entry ?? ?|)))
       (wrap623-row opening t (lambda () (modify-category-entry ?x ?|) (modify-category-entry ?? ?|) (modify-category-entry ?? ?<))))))"#
    );
    assert_interactive_parity(&form, expect_test::expect![["(15 24 24 23 24 23)"]]);
}

/// #18068 / #18533: warm-cache invalidation parity against GNU Emacs 31.1.
/// Warms the buffer's category word-wrap policy and layout cache via
/// `(redisplay t)` + `(vertical-motion 1)`, then mutates the SAME buffer's
/// category table in place via BOTH `(aset (char-category-set ?x) ?| t)` and
/// (separately) `(modify-category-entry ?x ?|)`, re-runs `(redisplay t)` and
/// `(vertical-motion 1)`, and asserts identical wrap points before/after.
#[test]
fn category_word_wrap_warm_cache_invalidates_on_in_place_aset_and_modify_category_entry() {
    let form = format!(
        r#"(progn {SUPPORT}
(let ((text (concat "supertag v0.4 " (make-string 60 ?x))))
 (let ((warm-aset
        (progn
          (switch-to-buffer (get-buffer-create "*wrap-warm-aset*"))
          (erase-buffer)
          (insert text)
          (set-category-table (copy-category-table))
          (setq-local word-wrap t truncate-lines nil truncate-partial-width-windows nil word-wrap-by-category t)
          (goto-char 1)
          (set-window-start (selected-window) 1 t)
          (let ((noninteractive nil) before after)
            (redisplay t)
            (vertical-motion 1)
            (setq before (point))
            (aset (char-category-set ?x) ?| t)
            (goto-char 1)
            (redisplay t)
            (vertical-motion 1)
            (setq after (point))
            (list before after))))
       (warm-modify
        (progn
          (switch-to-buffer (get-buffer-create "*wrap-warm-modify*"))
          (erase-buffer)
          (insert text)
          (set-category-table (copy-category-table))
          (setq-local word-wrap t truncate-lines nil truncate-partial-width-windows nil word-wrap-by-category t)
          (goto-char 1)
          (set-window-start (selected-window) 1 t)
          (let ((noninteractive nil) before after)
            (redisplay t)
            (vertical-motion 1)
            (setq before (point))
            (modify-category-entry ?x ?|)
            (goto-char 1)
            (redisplay t)
            (vertical-motion 1)
            (setq after (point))
            (list before after)))))
   (list warm-aset warm-modify))))"#
    );
    assert_interactive_parity(&form, expect_test::expect![["((15 24) (15 24))"]]);
}

#[test]
fn invisible_ellipsis_wrap_matches_gnu_with_word_wrap_on_and_off() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
(defun invis-wrap-probe (ww trunc prefix)
 (with-current-buffer (get-buffer-create "*invis-wrap-probe*")
  (erase-buffer)
  (setq-local word-wrap ww truncate-lines trunc truncate-partial-width-windows nil)
  (setq-local buffer-invisibility-spec '((outline . t)))
  (insert prefix)
  (let ((hs (point)))
   (insert "hidden")
   (put-text-property hs (point) 'invisible 'outline))
  (let ((ts (point)))
   (insert "TAIL\nNEXT\n")
   (goto-char 1)
   (set-window-start (selected-window) 1 t)
   (switch-to-buffer (current-buffer))
   (let ((noninteractive nil))
    (redisplay t)
    (let ((vm1 (save-excursion (goto-char 1) (vertical-motion 1) (point)))
          (pt-a (posn-col-row (posn-at-point (1+ ts))))
          (pt-next (posn-col-row (posn-at-point (+ ts 5)))))
     (list vm1 pt-a pt-next))))))
(list (window-body-width)
      (invis-wrap-probe nil nil (make-string 22 ?a))
      (invis-wrap-probe t nil (concat (make-string 14 ?a) " " (make-string 7 ?b)))
      (invis-wrap-probe t nil (concat (make-string 21 ?a) " "))
      (invis-wrap-probe t nil (make-string 22 ?a))
      (invis-wrap-probe nil t (make-string 22 ?a))))"#;
    assert_interactive_parity(
        form,
        expect_test::expect![[
            "(24 (29 (3 . 1) (0 . 2)) (16 (11 . 1) (0 . 2)) (29 (4 . 1) (0 . 2)) (29 (3 . 1) (0 . 2)) (34 (23 . 0) (0 . 1)))"
        ]],
    );
}

// GNU --batch does not perform interactive word wrapping, even if a form
// creates a terminal frame. Reuse the owned PTY/drainer and run each editor's
// actual event loop; the Lisp probe writes its result independently of ANSI.
fn assert_interactive_parity(form: &str, expected: expect_test::Expect) {
    let temp = tempfile::tempdir().unwrap();
    let script = temp.path().join("probe.el");
    fs::write(
        &script,
        format!(
            r#";;; -*- lexical-binding: t; -*-
(run-with-timer 0.2 nil
 (lambda ()
  (condition-case err
   (let ((result {form}))
    (with-temp-file (getenv "CATEGORY_WRAP_RESULT") (prin1 result (current-buffer)))
    (kill-emacs 0))
   (error (with-temp-file (getenv "CATEGORY_WRAP_RESULT") (prin1 err (current-buffer)))
          (kill-emacs 1)))))
"#
        ),
    )
    .unwrap();
    let run = |label: &str, binary: std::path::PathBuf| {
        let result = temp.path().join(
            ::neomacs_test_env::RelativeTestPath::new(format!("{label}.result"))
                .expect("relative test fixture path"),
        );
        run_editor(&binary, &script, &result);
        fs::read_to_string(&result).unwrap()
    };
    let gnu = || run("GNU", common::oracle_emacs_path());
    let neo = || run("Neomacs", common::neomacs_binary_path().into());
    match common::OracleMode::from_env() {
        common::OracleMode::Snapshot => expected.assert_eq(&neo()),
        common::OracleMode::Refresh => expected.assert_eq(&gnu()),
        common::OracleMode::Verify => {
            let reference = gnu();
            expected.assert_eq(&reference);
            assert_eq!(neo(), reference, "interactive word-wrap parity");
        }
        common::OracleMode::Live => assert_eq!(neo(), gnu(), "interactive word-wrap parity"),
    }
}

fn run_editor(binary: &Path, script: &Path, result: &Path) {
    let terminal = TestTerminal::with_size(12, 24);
    let slave = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&terminal.name)
        .unwrap();
    // The live editor runs under the same recorded identity as the batch
    // oracle probes, with its own per-case HOME and TMPDIR. It draws on the
    // PTY, so TERM is an explicit override of the profile's batch "dumb"
    // value rather than a raw environment assignment.
    let case_root = result.parent().unwrap();
    let home = case_root.join("home");
    let tmpdir = case_root.join("tmp");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&tmpdir).unwrap();
    let environment = CanonicalEnvironment::new(
        CanonicalProfile::Tui,
        home,
        tmpdir,
        common::oracle_sandbox::project_root(),
    )
    .expect("a canonical environment for the live terminal editor");
    let mut command = environment.command(binary);
    command
        .args(["-nw", "-Q", "--load"])
        .arg(script)
        .override_pin(CanonicalPin::Term, "screen-256color")
        .env("CATEGORY_WRAP_RESULT", result)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave))
        .new_session_with_controlling_tty();
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let output = terminal.finish_with_output();
    assert!(
        status.is_some_and(|status| status.success()),
        "{}: {:?}\n{}",
        binary.display(),
        status,
        String::from_utf8_lossy(&output)
    );
}
