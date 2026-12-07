#![cfg(unix)]
//! Paired TTY oracle test against attested GNU Emacs 31.1 for explicit
//! (`compose-region` / static `composition` text property) composition
//! validity and extent (`src/xdisp.c:6837-6886` `handle_composition_prop`,
//! `src/composite.c:421-455` `find_composition`, `src/composite.h:227-241`
//! `composition_valid_p`, `src/intervals.c:2135-2168` `get_property_and_range`).
//!
//! Covers all 7 contract surfaces:
//! (a) face change inside the composition
//! (b) point before / at-start / inside / at-end / after (`PT <= start || PT >= end`)
//! (c) truncated property (extent shorter than `COMPOSITION_LENGTH`)
//! (d) extended property (char inserted inside / `eq` property extended past declared end,
//!     including when narrowing/walk ends at the declared end)
//! (e) narrowing starting (or ending) inside the composition
//! (f) walk / hscroll starting inside or skipping past valid and invalid compositions
//! (g) composition in a truncated line (including overflow) and at `window-end`.

use std::time::Duration;

use neomacs_tui_tests::pair::{
    assert_pair_exact_display, boot_pair, eval_expression, read_both, resize_both,
};

fn run_explicit_composition_cases(cases: &[(&str, usize, &str)]) {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 24, 80);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn (menu-bar-mode -1) (redisplay t))"#,
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(400));

    for &(label, row_idx, expr) in cases {
        eval_expression(&mut gnu, &mut neo, expr);
        read_both(&mut gnu, &mut neo, Duration::from_millis(500));

        let gnu_grid = gnu.text_grid();
        let neo_grid = neo.text_grid();
        let gnu_cur = gnu.screen().cursor_position();
        let neo_cur = neo.screen().cursor_position();
        let row_gnu = gnu_grid[row_idx].trim_end();
        let row_neo = neo_grid[row_idx].trim_end();
        let next_gnu = if row_idx + 1 < 22 {
            gnu_grid[row_idx + 1].trim_end()
        } else {
            ""
        };
        let next_neo = if row_idx + 1 < 22 {
            neo_grid[row_idx + 1].trim_end()
        } else {
            ""
        };
        eprintln!(
            "CMP-TABLE | {label:<30} | GNU=({row_gnu:?}, r+1={next_gnu:?}, cur={gnu_cur:?}) | NEO=({row_neo:?}, r+1={next_neo:?}, cur={neo_cur:?})"
        );
        assert_pair_exact_display(label, &gnu, &neo);
    }
}

#[test]
fn explicit_composition_extent_and_validity_match_gnu_tty() {
    // Each case tuple: (label, focus_row_index, elisp_setup_form)
    let cases: &[(&str, usize, &str)] = &[
        (
            "a-face-inside",
            0,
            r#"(progn
                 (setq global-disable-point-adjustment nil)
                 (switch-to-buffer (get-buffer-create "*t-cmp-a*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (insert "\\mathbb{E} tail\n")
                 (compose-region 1 11 "@")
                 (put-text-property 8 9 'face 'bold)
                 (goto-char 1)
                 (redisplay t))"#,
        ),
        (
            "b1-pt-before",
            0,
            r#"(progn
                 (setq global-disable-point-adjustment t)
                 (switch-to-buffer (get-buffer-create "*t-cmp-b*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (insert "ab\\mathbb{E} tail\n")
                 (compose-region 3 13 "@")
                 (goto-char 1)
                 (redisplay t))"#,
        ),
        ("b2-pt-start", 0, r#"(progn (goto-char 3) (redisplay t))"#),
        ("b3-pt-inside", 0, r#"(progn (goto-char 7) (redisplay t))"#),
        ("b4-pt-end", 0, r#"(progn (goto-char 13) (redisplay t))"#),
        (
            "b5-pt-after",
            0,
            r#"(progn (setq global-disable-point-adjustment nil) (goto-char 15) (redisplay t))"#,
        ),
        (
            "c-truncated",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-c*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (insert "\\mathbb{E} tail\n")
                 (compose-region 1 11 "@")
                 (let ((inhibit-modification-hooks t))
                   (remove-text-properties 10 11 '(composition nil)))
                 (goto-char 1)
                 (redisplay t))"#,
        ),
        (
            "d1-insert-inherit",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-d1*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (insert "\\mathbb{E} tail\n")
                 (compose-region 1 11 "@")
                 (goto-char 5)
                 (let ((inhibit-modification-hooks t))
                   (insert-and-inherit "Z"))
                 (goto-char 1)
                 (redisplay t))"#,
        ),
        (
            "d2-extend-eq",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-d2*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (insert "\\mathbb{E} tail\n")
                 (compose-region 1 11 "@")
                 (let ((inhibit-modification-hooks t))
                   (put-text-property 11 12 'composition (get-text-property 1 'composition)))
                 (goto-char 1)
                 (redisplay t))"#,
        ),
        (
            "d3-extend-at-walk-end",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-d3*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (insert "\\mathbb{E}x")
                 (compose-region 1 11 "@")
                 (let ((inhibit-modification-hooks t))
                   (put-text-property 11 12 'composition (get-text-property 1 'composition)))
                 (narrow-to-region 1 11)
                 (goto-char 1)
                 (redisplay t))"#,
        ),
        (
            "e1-narrow-start-inside",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-e1*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (insert "\\mathbb{E} tail\n")
                 (compose-region 1 11 "@")
                 (narrow-to-region 3 (point-max))
                 (goto-char (point-min))
                 (redisplay t))"#,
        ),
        (
            "e2-narrow-start-inside-eq-len",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-e2*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (insert "xx\\mathbb{E}ab tail\n")
                 (compose-region 1 11 "@")
                 (let ((inhibit-modification-hooks t))
                   (put-text-property 11 13 'composition (get-text-property 1 'composition)))
                 (narrow-to-region 3 (point-max))
                 (goto-char (point-min))
                 (redisplay t))"#,
        ),
        (
            "e3-narrow-end-inside",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-e3*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (insert "\\mathbb{E} tail\n")
                 (compose-region 1 11 "@")
                 (narrow-to-region 1 6)
                 (goto-char 1)
                 (redisplay t))"#,
        ),
        (
            "f1-window-start-inside",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-f1*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (insert (make-string 75 ?a) "\\mathbb{E} tail\n")
                 (compose-region 76 86 "@")
                 (goto-char 87)
                 (set-window-start (selected-window) 79)
                 (redisplay t))"#,
        ),
        (
            "f2-hscroll-valid-visible",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-f2*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines t)
                 (setq-local auto-hscroll-mode nil)
                 (insert "01234\\mathbb{E}" (make-string 80 ?z) "\n")
                 (compose-region 6 16 "@")
                 (goto-char 1)
                 (set-window-hscroll (selected-window) 3)
                 (redisplay t))"#,
        ),
        (
            "f3-hscroll-past-valid",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-f3*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines t)
                 (setq-local auto-hscroll-mode nil)
                 (insert "01234\\mathbb{E}" (make-string 80 ?z) "\n")
                 (compose-region 6 16 "@")
                 (goto-char 30)
                 (set-window-hscroll (selected-window) 8)
                 (redisplay t))"#,
        ),
        (
            "f4-hscroll-past-invalid-trunc",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-f4*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines t)
                 (setq-local auto-hscroll-mode nil)
                 (insert "01234\\mathbb{E}" (make-string 80 ?z) "\n")
                 (compose-region 6 16 "@")
                 (let ((inhibit-modification-hooks t))
                   (remove-text-properties 15 16 '(composition nil)))
                 (goto-char 30)
                 (set-window-hscroll (selected-window) 8)
                 (redisplay t))"#,
        ),
        (
            "f5-hscroll-past-pt-inside",
            0,
            r#"(progn
                 (setq global-disable-point-adjustment t)
                 (switch-to-buffer (get-buffer-create "*t-cmp-f5*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines t)
                 (setq-local auto-hscroll-mode nil)
                 (insert "01234\\mathbb{E}" (make-string 80 ?z) "\n")
                 (compose-region 6 16 "@")
                 (goto-char 10)
                 (set-window-hscroll (selected-window) 8)
                 (redisplay t))"#,
        ),
        (
            "g1-trunc-fits-col78",
            0,
            r#"(progn
                 (setq global-disable-point-adjustment nil)
                 (switch-to-buffer (get-buffer-create "*t-cmp-g1*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines t)
                 (set-window-hscroll (selected-window) 0)
                 (insert (make-string 78 ?a) "\\mathbb{E}tail\nline2\n")
                 (compose-region 79 89 "@")
                 (put-text-property 84 85 'face 'bold)
                 (goto-char 1)
                 (redisplay t))"#,
        ),
        (
            "g2-trunc-at-col79",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-g2*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines t)
                 (set-window-hscroll (selected-window) 0)
                 (insert (make-string 79 ?a) "\\mathbb{E}tail\nline2\n")
                 (compose-region 80 90 "@")
                 (goto-char 1)
                 (redisplay t))"#,
        ),
        (
            "g3-trunc-invalid-nl-overflow",
            0,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-g3*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines t)
                 (set-window-hscroll (selected-window) 0)
                 (insert (make-string 80 ?a) "X\nline2\n")
                 (compose-region 81 83 "@")
                 (let ((inhibit-modification-hooks t))
                   (remove-text-properties 82 83 '(composition nil)))
                 (goto-char 1)
                 (redisplay t))"#,
        ),
        (
            "g4-window-end-last-row",
            21,
            r#"(progn
                 (switch-to-buffer (get-buffer-create "*t-cmp-g4*"))
                 (widen) (erase-buffer)
                 (setq-local truncate-lines nil)
                 (set-window-hscroll (selected-window) 0)
                 (dotimes (i 21) (insert (format "L%02d\n" (1+ i))))
                 (let ((s (point)))
                   (insert "\\mathbb{E} tail\nL23\n")
                   (compose-region s (+ s 10) "@")
                   (put-text-property (+ s 7) (+ s 8) 'face 'bold))
                 (goto-char 1)
                 (redisplay t))"#,
        ),
    ];
    run_explicit_composition_cases(cases);
}
