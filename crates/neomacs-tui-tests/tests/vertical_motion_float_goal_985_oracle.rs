#![cfg(unix)]
//! #985 on a text terminal: a float `vertical-motion` COLS is converted by
//! GNU `window_column_x` (`src/indent.c:2176-2186`), whose `+ 0.5` rounding
//! is the only loss. A terminal cell is one pixel, so `(cons 11.9 1)` is the
//! 12th column -- not the 11th.
//!
//! The row is the issue's package-free reproducer: two ASCII lines with a
//! `(space :align-to 11)` overlay each, so the content column axis and the
//! pixel axis stay equal while the float fraction still decides the stop.

use std::time::Duration;

use neomacs_tui_tests::TuiSession;
use neomacs_tui_tests::pair::{boot_pair, eval_expression, wait_for_both};

const PREFIX: &str = "vm985=";

fn result(session: &TuiSession) -> Vec<String> {
    session
        .text_grid()
        .into_iter()
        .filter_map(|row| row.trim_end().strip_prefix(PREFIX).map(str::to_owned))
        .collect()
}

#[test]
fn vertical_motion_float_cols_rounds_like_gnu_on_a_terminal() {
    let (mut gnu, mut neo) = boot_pair("");
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (switch-to-buffer (generate-new-buffer "*vm985*"))
             (insert "aa b\nccccd\n")
             (let ((o1 (make-overlay 3 4))
                   (o2 (make-overlay 6 10)))
               (overlay-put o1 'evaporate t)
               (overlay-put o1 'display (list 'space :align-to 11))
               (overlay-put o2 'evaporate t)
               (overlay-put o2 'display (list 'space :align-to 11)))
             (goto-char (point-min))
             (redisplay t)
             (sit-for 0.1)
             (let (results)
               (dolist (col '(11 11.3 11.4 11.5 11.6 11.9 12.0))
                 (goto-char (point-min))
                 (end-of-line)
                 (vertical-motion (cons col 1))
                 (push (list col (point)) results))
               (goto-char (point-min))
               (end-of-line)
               (call-interactively #'next-line)
               (push (list 'next-line (point)) results)
               ;; H1: the auto-hscroll trigger decides in PIXELS. Point at the
               ;; stretched row's end is at cell x 10, far from the 5-cell
               ;; left margin, so the explicit hscroll 2 must survive; a
               ;; logical-column trigger (current-column - hscroll = 2)
               ;; would reset it to 0.
               (setq auto-hscroll-mode t)
               (set-window-hscroll nil 2)
               (goto-char (point-min))
               (end-of-line)
               (redisplay t)
               (sit-for 0.1)
               (push (list 'hscroll-keep (window-hscroll)
                           (car (posn-x-y (posn-at-point))))
                     results)
               (set-window-hscroll nil 0)
               (switch-to-buffer (generate-new-buffer "*vm985-results*"))
               (dolist (r (nreverse results))
                 (insert (format "vm985=%S\n" r)))
               (goto-char (point-min))
               (redisplay t)))"#,
    );
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(5), |grid| {
        grid.iter().filter(|row| row.starts_with(PREFIX)).count() == 9
    })
    .require();
    let oracle = result(&gnu);
    assert_eq!(oracle.len(), 9, "GNU motion result rows: {oracle:?}");
    assert_eq!(
        &oracle[..],
        [
            "(11 10)",
            "(11.3 10)",
            "(11.4 10)",
            "(11.5 11)",
            "(11.6 11)",
            "(11.9 11)",
            "(12.0 11)",
            "(next-line 11)",
            "(hscroll-keep 2 10)",
        ]
    );
    assert_eq!(result(&neo), oracle);
}
