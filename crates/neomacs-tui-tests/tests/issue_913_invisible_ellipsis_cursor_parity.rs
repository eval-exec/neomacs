#![cfg(unix)]
//! Issue #913: invisible-text ellipsis and hidden-point cursor placement must
//! match GNU Emacs 31.1 cell-for-cell (both rendered grid and hardware cursor
//! position) in TTY frames across the entire "point with no exact glyph on a
//! row" class:
//! - wrapped row with `display-line-numbers` + `visual-line-mode` + ellipsis
//! - wrapped row without `display-line-numbers`
//! - mid-row ellipsis and short EOL ellipsis
//! - split ellipsis across a wrap boundary
//! - word-wrap break directly before ellipsis (whole ellipsis moves to row 1)
//! - full-row wrap before ellipsis and before invisible-without-ellipsis
//! - truncated row with ellipsis
//! - display-string replacement covering point (start, interior, preceded by
//!   invisible text)

use std::time::Duration;

use neomacs_tui_tests::pair::{
    assert_pair_exact_display, boot_pair, eval_expression, read_both, resize_both,
};

#[test]
fn issue_913_invisible_ellipsis_cursor_positions_match_gnu_tty() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 24, 80);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));

    let cases: &[(&str, &str)] = &[
        (
            "913-wrap-ellipsis-lnum-mid",
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-913-1*"))
                 (erase-buffer)
                 (setq-local display-line-numbers t)
                 (setq-local word-wrap t)
                 (setq-local truncate-lines nil)
                 (setq-local buffer-invisibility-spec '((outline . t) t))
                 (insert (make-string 72 ?a) (make-string 20 ?x) "TAIL\n")
                 (put-text-property 73 93 'invisible 'outline)
                 (goto-char 78)
                 (redisplay t))"#,
        ),
        (
            "913-wrap-ellipsis-lnum-start",
            r#"(progn
                 (goto-char 73)
                 (redisplay t))"#,
        ),
        (
            "913-wrap-ellipsis-lnum-last",
            r#"(progn
                 (goto-char 92)
                 (redisplay t))"#,
        ),
        (
            "913-wrap-ellipsis-no-lnum",
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-913-2*"))
                 (erase-buffer)
                 (setq-local display-line-numbers nil)
                 (setq-local word-wrap t)
                 (setq-local truncate-lines nil)
                 (setq-local buffer-invisibility-spec '((outline . t) t))
                 (insert (make-string 76 ?a) (make-string 20 ?x) "TAIL\n")
                 (put-text-property 77 97 'invisible 'outline)
                 (goto-char 82)
                 (redisplay t))"#,
        ),
        (
            "913-ellipsis-mid-row",
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-913-3*"))
                 (erase-buffer)
                 (setq-local display-line-numbers nil)
                 (setq-local word-wrap nil)
                 (setq-local truncate-lines nil)
                 (setq-local buffer-invisibility-spec '((outline . t) t))
                 (insert (make-string 10 ?a) (make-string 20 ?x) "TAIL\n")
                 (put-text-property 11 31 'invisible 'outline)
                 (goto-char 16)
                 (redisplay t))"#,
        ),
        (
            "913-ellipsis-eol-short",
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-913-4*"))
                 (erase-buffer)
                 (setq-local display-line-numbers nil)
                 (setq-local word-wrap nil)
                 (setq-local truncate-lines nil)
                 (setq-local buffer-invisibility-spec '((outline . t) t))
                 (insert (make-string 10 ?a) (make-string 20 ?x) "\nnext\n")
                 (put-text-property 11 31 'invisible 'outline)
                 (goto-char 16)
                 (redisplay t))"#,
        ),
        (
            "913-ellipsis-split-wrap",
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-913-5*"))
                 (erase-buffer)
                 (setq-local display-line-numbers t)
                 (setq-local word-wrap nil)
                 (setq-local truncate-lines nil)
                 (setq-local buffer-invisibility-spec '((outline . t) t))
                 (insert (make-string 74 ?a) (make-string 20 ?x) "TAIL\n")
                 (put-text-property 75 95 'invisible 'outline)
                 (goto-char 80)
                 (redisplay t))"#,
        ),
        (
            "913-word-wrap-space-before-ellipsis",
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-913-6*"))
                 (erase-buffer)
                 (setq-local display-line-numbers t)
                 (setq-local word-wrap t)
                 (setq-local truncate-lines nil)
                 (setq-local buffer-invisibility-spec '((outline . t) t))
                 (insert (make-string 73 ?a) " " (make-string 20 ?x) "TAIL\n")
                 (put-text-property 75 95 'invisible 'outline)
                 (goto-char 80)
                 (redisplay t))"#,
        ),
        (
            "913-fullrow-no-ellipsis",
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-913-7*"))
                 (erase-buffer)
                 (setq-local display-line-numbers t)
                 (setq-local word-wrap nil)
                 (setq-local truncate-lines nil)
                 (setq-local buffer-invisibility-spec '((outline . t) t))
                 (insert (make-string 75 ?a) (make-string 20 ?x) "TAIL\n")
                 (put-text-property 76 96 'invisible t)
                 (goto-char 81)
                 (redisplay t))"#,
        ),
        (
            "913-truncated-ellipsis",
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-913-8*"))
                 (erase-buffer)
                 (setq-local display-line-numbers nil)
                 (setq-local truncate-lines t)
                 (setq-local buffer-invisibility-spec '((outline . t) t))
                 (insert (make-string 10 ?a) (make-string 20 ?x) "TAIL\n")
                 (put-text-property 11 31 'invisible 'outline)
                 (goto-char 16)
                 (redisplay t))"#,
        ),
        (
            "913-dispstr-interior",
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-913-9*"))
                 (erase-buffer)
                 (setq-local display-line-numbers nil)
                 (setq-local truncate-lines nil)
                 (insert (make-string 10 ?a) (make-string 20 ?x) "TAIL\n")
                 (put-text-property 11 31 'display "REPL")
                 (goto-char 16)
                 (redisplay t))"#,
        ),
        (
            "913-invis-t-before-dispstr",
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-913-10*"))
                 (erase-buffer)
                 (setq-local display-line-numbers nil)
                 (setq-local truncate-lines nil)
                 (setq-local buffer-invisibility-spec '((outline . t) t))
                 (insert (make-string 10 ?a) (make-string 5 ?y) (make-string 10 ?x) "TAIL\n")
                 (put-text-property 11 16 'invisible t)
                 (put-text-property 16 26 'display "REPL")
                 (goto-char 13)
                 (redisplay t))"#,
        ),
    ];

    for (label, expr) in cases {
        eval_expression(&mut gnu, &mut neo, expr);
        read_both(&mut gnu, &mut neo, Duration::from_millis(600));
        assert_pair_exact_display(label, &gnu, &neo);
    }
}
