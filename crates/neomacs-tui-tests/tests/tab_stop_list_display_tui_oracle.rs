#![cfg(unix)]
//! Attested TUI oracle (`TextAndCells`) proving display `'\t'` layout ignores
//! `tab-stop-list` and depends solely on `tab-width`, and that
//! `(current-column)` updates after `(setq-local tab-width 4)` + `(redisplay t)`.
//!
//! GNU Emacs 31.1 (`a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! - `src/xdisp.c:3411,33856-33886`: display `'\t'` uses `it->tab_width` only.
//! - `lisp/indent.el:680-690`: `tab-stop-list` is solely for `tab-to-tab-stop`.
//! - `src/buffer.c:2351`: `set_buffer_internal_2` clears `last_known_column_point`.

use neomacs_tui_tests::TuiSession;
use neomacs_tui_tests::pair::{
    assert_pair_exact_display, boot_pair, eval_expression, settle_session, wait_for_both,
};
use std::time::Duration;

fn assert_tab_case_matches_gnu(
    gnu: &mut TuiSession,
    neo: &mut TuiSession,
    label: &str,
    setup_elisp: &str,
    expected_metrics: &str,
) {
    // GNU `tab-width` is a `DEFVAR_PER_BUFFER` with no `set-buffer-redisplay`
    // watcher (`src/buffer.c:5251`), so an interactive `(setq-local tab-width 4)`
    // with unchanged `MODIFF` and `PT` only repaints `*tsl-tui*` on a
    // `(force-window-update)` (`src/window.c:4500-4505`, `src/xdisp.c:17578-17608`),
    // and only visits the echo area (`set_buffer_internal_2`, clearing
    // `last_known_column_point`) when `update_miniwindow_p` is set
    // (`src/xdisp.c:18043`, triggered here by `(message "tsl-sync")`).
    // `force-window-update` also forces GNU to re-layout after `tab-stop-list`
    // changes, proving display ignores `tab-stop-list` even on a full repaint.
    let expression = format!(
        r#"(progn (when (get-buffer "*tsl-tui*") (kill-buffer "*tsl-tui*")) (switch-to-buffer (get-buffer-create "*tsl-tui*")) (delete-other-windows) (insert "\tX\n") (goto-char 2) (redisplay t) (let ((r0 (list tab-width tab-stop-list (current-column) (car (posn-col-row (posn-at-point)))))) {setup_elisp} (message "tsl-sync") (force-window-update) (redisplay t) (let ((r1 (list tab-width tab-stop-list (current-column) (car (posn-col-row (posn-at-point)))))) (format "tsl:%s:%S" "{label}" (list r0 r1)))))"#
    );
    eval_expression(gnu, neo, &expression);
    let expected = format!("\"tsl:{label}:{expected_metrics}\"");
    let completed = |grid: &[String]| {
        grid.last()
            .is_some_and(|row| row.trim() == expected.as_str())
    };
    wait_for_both(gnu, neo, Duration::from_secs(10), completed).require();
    // Drain any post-eval redraw burst until both screens stabilize, so
    // exact-display comparison never observes a half-flushed GNU or Neo frame.
    std::thread::scope(|scope| {
        scope.spawn(|| settle_session(gnu));
        scope.spawn(|| settle_session(neo));
    });
    for session in [&*gnu, &*neo] {
        let grid = session.text_grid();
        assert!(
            completed(&grid),
            "{} did not finish {label} with {expected}:\n{}",
            session.name,
            grid.join("\n")
        );
    }
    assert_pair_exact_display(label, gnu, neo);
}

#[test]
fn tab_stop_list_ignored_by_display_and_current_column_tracks_tab_width_tui() {
    let (mut gnu, mut neo) = boot_pair("");
    assert_tab_case_matches_gnu(
        &mut gnu,
        &mut neo,
        "default-tw-8",
        "",
        "((8 nil 8 8) (8 nil 8 8))",
    );
    assert_tab_case_matches_gnu(
        &mut gnu,
        &mut neo,
        "tsl-30-with-tw-8",
        "(setq-local tab-stop-list '(30))",
        "((8 nil 8 8) (8 (30) 8 8))",
    );
    assert_tab_case_matches_gnu(
        &mut gnu,
        &mut neo,
        "tw-4-with-tsl-30",
        "(setq-local tab-stop-list '(30)) (redisplay t) (setq-local tab-width 4)",
        "((8 nil 8 8) (4 (30) 4 4))",
    );
    assert_tab_case_matches_gnu(
        &mut gnu,
        &mut neo,
        "tw-4-after-clearing-tsl",
        "(setq-local tab-stop-list '(30)) (redisplay t) (setq-local tab-width 4) (redisplay t) (setq-local tab-stop-list nil)",
        "((8 nil 8 8) (4 nil 4 4))",
    );
}
