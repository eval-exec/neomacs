#![cfg(unix)]
//! Issue #898: `scroll-margin` must be honored on `end-of-buffer` (`M->`),
//! `recenter`, and `eshell-mode` output accumulation — cell-for-cell against
//! GNU Emacs 31.1.
//!
//! Two GNU contracts govern this path:
//! 1. `Frecenter` (`src/window.c:7288, 7324, 7396, 7431`) clips the target
//!    line by `window_scroll_margin (w, MARGIN_IN_LINES)` (which caps
//!    `scroll-margin` via `maximum-scroll-margin`, `src/window.c:6207`).
//! 2. Redisplay's bottom scroll-margin check (`src/xdisp.c:19440, 20851`)
//!    measures against the window's text-area height (`window_box_height`),
//!    NOT the count of laid-out rows ending at ZV: blank space below ZV is
//!    still window height, so `recenter -3` (from `end-of-buffer`) and
//!    `recenter -1` (from `eshell-mode`) must stay put instead of cascading
//!    down into a 2-3 row viewport.

use std::time::Duration;

use neomacs_tui_tests::TuiSession;
use neomacs_tui_tests::pair::{
    assert_pair_exact_display, boot_pair, eval_expression_within, read_both, resize_both,
    wait_for_both,
};

/// Resize both PTYs and wait fail-closed until both editors have repainted the
/// resized `*scratch*` mode line at row `rows - 2`.
fn resize_and_wait(gnu: &mut TuiSession, neo: &mut TuiSession, rows: u16, cols: u16) {
    resize_both(gnu, neo, rows, cols);
    let target_rows = usize::from(rows);
    let mode_line_row = target_rows - 2;
    let resized = |grid: &[String]| {
        grid.len() == target_rows
            && grid
                .get(mode_line_row)
                .is_some_and(|row| row.contains("*scratch*"))
    };
    wait_for_both(gnu, neo, Duration::from_secs(10), resized).require();
    for (label, session) in [("GNU", &*gnu), ("Neomacs", &*neo)] {
        let grid = session.text_grid();
        assert!(
            resized(&grid),
            "{label} did not repaint resized {rows}x{cols} *scratch* frame:\n{}",
            grid.join("\n")
        );
    }
    read_both(gnu, neo, Duration::from_millis(300));
}

/// Evaluate an `M-:` form that ends with `(message "<TAG>=%S" ...)` and wait
/// fail-closed until both editors display the quoted return value `"<TAG>=(`
/// in the echo area.
///
/// Waiting only for `eval_expression`'s `minibuffer_exited` barrier plus a
/// fixed `read_both` timeout races under load: any `(redisplay t)` inside the
/// `progn` (such as `(eshell) (redisplay t)` before a 50-command loop) clears
/// `Eval:`/`Minibuf` and satisfies `minibuffer_exited` while the loop is still
/// executing. The quoted `"<TAG>=(` echo-area string is printed by
/// `eval-expression` only after the entire `progn` finishes, and cannot match
/// the unsubmitted `"<TAG>=%S"` source text.
fn eval_and_wait_result(
    gnu: &mut TuiSession,
    neo: &mut TuiSession,
    expression: &str,
    tag: &str,
    timeout: Duration,
) {
    eval_expression_within(gnu, neo, expression, timeout);
    let needle = format!("\"{tag}=(");
    let done = |grid: &[String]| grid.last().is_some_and(|row| row.contains(needle.as_str()));
    wait_for_both(gnu, neo, timeout, done).require();
    for (label, session) in [("GNU", &*gnu), ("Neomacs", &*neo)] {
        let grid = session.text_grid();
        assert!(
            done(&grid),
            "{label} did not display completion marker {needle:?} within {timeout:?}:\n{}",
            grid.join("\n")
        );
    }
    read_both(gnu, neo, Duration::from_millis(300));
}

#[test]
fn scroll_margin_end_of_buffer_and_recenter_match_gnu_display() {
    let (mut gnu, mut neo) = boot_pair("");
    // 42x80 gives a 39-40 row body where `scroll-margin = 9` is unclipped
    // under the default `maximum-scroll-margin = 0.25`.
    resize_and_wait(&mut gnu, &mut neo, 42, 80);

    eval_and_wait_result(
        &mut gnu,
        &mut neo,
        r#"(progn
             (setq scroll-margin 9)
             (switch-to-buffer (get-buffer-create "*issue-898-eob*"))
             (erase-buffer)
             (dotimes (i 200) (insert (format "line %03d\n" (1+ i))))
             (goto-char (point-min))
             (set-window-start nil (point-min))
             (redisplay t)
             (end-of-buffer)
             (redisplay t)
             (message "EOB=%S" (list (window-body-height)
                                     (line-number-at-pos)
                                     (line-number-at-pos (window-start))
                                     (cdr (posn-col-row (posn-at-point))))))"#,
        "EOB",
        Duration::from_secs(10),
    );
    assert_pair_exact_display("issue-898-end-of-buffer-42x80", &gnu, &neo);

    eval_and_wait_result(
        &mut gnu,
        &mut neo,
        r#"(progn
             (goto-char (point-max))
             (recenter -1)
             (redisplay t)
             (message "REC1=%S" (list (line-number-at-pos (window-start))
                                      (cdr (posn-col-row (posn-at-point))))))"#,
        "REC1",
        Duration::from_secs(10),
    );
    assert_pair_exact_display("issue-898-recenter-minus-1-42x80", &gnu, &neo);

    eval_and_wait_result(
        &mut gnu,
        &mut neo,
        r#"(progn
             (goto-char (point-max))
             (recenter 0)
             (redisplay t)
             (message "REC0=%S" (list (line-number-at-pos (window-start))
                                      (cdr (posn-col-row (posn-at-point))))))"#,
        "REC0",
        Duration::from_secs(10),
    );
    assert_pair_exact_display("issue-898-recenter-0-42x80", &gnu, &neo);

    // Jumping straight to `point-max` without `recenter` must recenter to the
    // middle of the window and not cascade down.
    eval_and_wait_result(
        &mut gnu,
        &mut neo,
        r#"(progn
             (goto-char (point-min))
             (set-window-start nil (point-min))
             (redisplay t)
             (goto-char (point-max))
             (redisplay t)
             (message "GOTO=%S" (list (line-number-at-pos (window-start))
                                      (cdr (posn-col-row (posn-at-point))))))"#,
        "GOTO",
        Duration::from_secs(10),
    );
    assert_pair_exact_display("issue-898-goto-point-max-42x80", &gnu, &neo);
}

#[test]
fn scroll_margin_eshell_output_and_eob_match_gnu_display() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_and_wait(&mut gnu, &mut neo, 42, 80);

    eval_and_wait_result(
        &mut gnu,
        &mut neo,
        r#"(progn
             (setq scroll-margin 9)
             (require 'eshell)
             (setq eshell-banner-message ""
                   eshell-prompt-function (lambda () "$ ")
                   eshell-prompt-regexp "^\\$ ")
             (eshell)
             (redisplay t)
             (dotimes (i 50)
               (goto-char (point-max))
               (insert (format "echo line-%03d" (1+ i)))
               (eshell-send-input)
               (redisplay t))
             (message "ESH=%S" (list (window-body-height)
                                     (line-number-at-pos)
                                     (line-number-at-pos (window-start))
                                     (cdr (posn-col-row (posn-at-point))))))"#,
        "ESH",
        Duration::from_secs(25),
    );
    assert_pair_exact_display("issue-898-eshell-after-50-commands", &gnu, &neo);

    eval_and_wait_result(
        &mut gnu,
        &mut neo,
        r#"(progn
             (goto-char (point-min))
             (redisplay t)
             (end-of-buffer)
             (redisplay t)
             (message "ESHEOB=%S" (list (line-number-at-pos)
                                        (line-number-at-pos (window-start))
                                        (cdr (posn-col-row (posn-at-point))))))"#,
        "ESHEOB",
        Duration::from_secs(10),
    );
    assert_pair_exact_display("issue-898-eshell-after-eob", &gnu, &neo);
}
