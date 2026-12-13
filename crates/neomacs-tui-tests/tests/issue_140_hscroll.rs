#![cfg(unix)]
//! Issue #140: with `truncate-lines` non-nil, `C-e` to the end of a line that
//! extends past the window's right edge must auto-hscroll so the cursor stays
//! visible — matching GNU's `hscroll_window_tree` exactly. Before the fix
//! neomacs left `window-hscroll` at 0 and dropped the cursor off-screen.
//!
//! Two branches of GNU's centering target are exercised (the difference is
//! GNU `ITERATOR_AT_END_OF_LINE_P` = the char AT point is a newline):
//!   * point at EOB, no trailing newline  -> centering, `text_cols/2`  (hscroll 220)
//!   * point before a trailing newline    -> end-of-line, `text_cols-4` (hscroll 144)
//!
//! Both must equal live GNU's `window-hscroll`.
use crate::support;

use neomacs_tui_tests::TuiSession;
use std::time::Duration;
use support::*;

/// Read `(window-hscroll)` out of one editor via a uniquely-marked message.
fn window_hscroll(s: &mut TuiSession) -> i64 {
    eval_expression_one(s, "(message \"HSXX%dXX\" (window-hscroll))");
    s.read(Duration::from_millis(500));
    let (rows, _) = s.screen_size();
    for r in (0..rows).rev() {
        let t = s.row_text(r);
        if let Some(i) = t.find("HSXX") {
            let n: String = t[i + 4..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(v) = n.parse::<i64>() {
                return v;
            }
        }
    }
    -1
}

/// Run `setup` (which inserts a long line + sets truncate-lines + goes to BOL),
/// press C-e on both editors, assert exact display parity (cursor, truncation
/// glyphs, mode line, cell attributes), and return (gnu_hscroll, neo_hscroll,
/// gnu_cursor, neo_cursor).
fn ctrl_e_scenario(label: &str, setup: &str) -> (i64, i64, (u16, u16), (u16, u16)) {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 160);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    eval_expression(&mut gnu, &mut neo, setup);
    read_both(&mut gnu, &mut neo, Duration::from_millis(900));
    send_both(&mut gnu, &mut neo, "C-e");
    read_both(&mut gnu, &mut neo, Duration::from_secs(1));
    assert_pair_exact_display(label, &gnu, &neo);
    let gc = gnu.screen().cursor_position();
    let nc = neo.screen().cursor_position();
    let gh = window_hscroll(&mut gnu);
    let nh = window_hscroll(&mut neo);
    (gh, nh, gc, nc)
}

fn assert_matches_gnu(label: &str, gh: i64, nh: i64, gc: (u16, u16), nc: (u16, u16)) {
    eprintln!(
        "issue#140 [{label}]: GNU hscroll={gh} cursor={gc:?}  NEO hscroll={nh} cursor={nc:?}"
    );
    assert!(
        gh > 0,
        "[{label}] precondition: GNU must auto-hscroll (got {gh})"
    );
    assert_eq!(nh, gh, "[{label}] neomacs window-hscroll must equal GNU's");
    assert_eq!(
        nc, gc,
        "[{label}] neomacs cursor row and column must exactly equal GNU's",
    );
}

// ── FOLLOW-UP A: manual hscroll must stick (suspend_auto_hscroll) ──────────

/// FOLLOW-UP A: a manual `scroll-left` WITHOUT moving point must NOT be
/// overridden by the auto-hscroll redisplay pass — GNU `set_window_hscroll`
/// (via scroll-left) sets `w->suspend_auto_hscroll`, which `hscroll_window_tree`
/// STEP 5 honors until window point explicitly moves.  Then moving point far
/// right un-suspends (STEP 4) and auto-hscroll fires again.  neomacs must match
/// GNU's `window-hscroll` at every step.
#[test]
fn issue_140_manual_scroll_left_sticks_then_unsuspends() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 160);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    // Long truncated line; leave point at BOL so a recompute (if it fired)
    // would reset hscroll to 0.
    eval_expression(
        &mut gnu,
        &mut neo,
        "(progn (erase-buffer) (setq truncate-lines t) \
         (insert (make-string 300 ?x) 10) (goto-char (point-min)) nil)",
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(900));

    // Manually scroll left 50 columns WITHOUT moving point, then force a
    // redisplay. With point at column 0 and hscroll 50, point sits in the
    // left margin, so WITHOUT suspend the auto-hscroll pass would pull
    // hscroll back toward 0. suspend must keep it at 50.
    eval_expression(
        &mut gnu,
        &mut neo,
        "(progn (scroll-left 50) (redisplay) nil)",
    );
    read_both(&mut gnu, &mut neo, Duration::from_secs(1));
    let gh = window_hscroll(&mut gnu);
    let nh = window_hscroll(&mut neo);
    eprintln!("issue#140 [A/manual-stick]: GNU hscroll={gh}  NEO hscroll={nh}");
    assert_eq!(
        gh, 50,
        "[A] precondition: GNU manual scroll-left must stick"
    );
    assert_eq!(
        nh, gh,
        "[A] neomacs manual scroll-left must stick (suspend_auto_hscroll), matching GNU"
    );

    // Now move point far to the right (C-e -> end of the 300-x line). Point
    // explicitly changed, so STEP 4 un-suspends and auto-hscroll fires again
    // on both editors.
    send_both(&mut gnu, &mut neo, "C-e");
    read_both(&mut gnu, &mut neo, Duration::from_secs(1));
    let gh2 = window_hscroll(&mut gnu);
    let nh2 = window_hscroll(&mut neo);
    eprintln!("issue#140 [A/unsuspend]: GNU hscroll={gh2}  NEO hscroll={nh2}");
    assert!(
        gh2 > 50,
        "[A] precondition: GNU must auto-hscroll past the manual 50 after point moves (got {gh2})"
    );
    assert_eq!(
        nh2, gh2,
        "[A] after point moves, neomacs auto-hscroll un-suspends and matches GNU"
    );
    assert_pair_exact_display(
        "issue_140_manual_scroll_left_sticks_then_unsuspends",
        &gnu,
        &neo,
    );
}

// ── FOLLOW-UP B: line-number gutter offset ────────────────────────────────

/// FOLLOW-UP B: with `display-line-numbers` on, the gutter consumes columns at
/// the left, so the usable line-text width is `body_cols - gutter_cols`. GNU
/// subtracts `x_offset` (the gutter pixel width) in the hscroll math, which
/// shifts `window-hscroll` versus the no-line-numbers case. neomacs must match
/// GNU's value with the gutter present.
#[test]
fn issue_140_ce_with_line_numbers_matches_gnu() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 160);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    eval_expression(
        &mut gnu,
        &mut neo,
        "(progn (erase-buffer) (setq truncate-lines t) (setq display-line-numbers t) \
         (insert (make-string 300 ?x) 10) (goto-char (point-min)) nil)",
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(900));
    send_both(&mut gnu, &mut neo, "C-e");
    read_both(&mut gnu, &mut neo, Duration::from_secs(1));
    let gh = window_hscroll(&mut gnu);
    let nh = window_hscroll(&mut neo);
    eprintln!("issue#140 [B/line-numbers]: GNU hscroll={gh}  NEO hscroll={nh}");
    assert!(
        gh > 0,
        "[B] precondition: GNU must auto-hscroll with line numbers on (got {gh})"
    );
    assert_eq!(
        nh, gh,
        "[B] neomacs window-hscroll with the line-number gutter must equal GNU's"
    );
    assert_pair_exact_display("issue_140_ce_with_line_numbers_matches_gnu", &gnu, &neo);
}

/// GNU `move_it_in` can cross `first_visible_x` in the middle of one display
/// item (for example, a tab).  It still emits the pending line number before
/// that item's visible part, and `insert_left_trunc_glyphs` overwrites the
/// line-number field's first glyph.  The truncation target is therefore a row
/// structure choice, not a consequence of whether the source walk lands on or
/// crosses the horizontal-scroll boundary.
#[test]
fn issue_140_tab_crossing_hscroll_with_line_numbers_matches_gnu() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 160);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    eval_expression(
        &mut gnu,
        &mut neo,
        "(progn (erase-buffer) (setq truncate-lines t) (setq display-line-numbers t) \
         (insert 9 (make-string 300 ?x) 10) (goto-char (point-min)) nil)",
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(900));
    eval_expression(
        &mut gnu,
        &mut neo,
        "(progn (scroll-left 5) (redisplay) nil)",
    );
    read_both(&mut gnu, &mut neo, Duration::from_secs(1));

    let gh = window_hscroll(&mut gnu);
    let nh = window_hscroll(&mut neo);
    assert_eq!(gh, 5, "precondition: GNU manual hscroll must stick");
    assert_eq!(nh, gh, "Neomacs hscroll must match GNU");
    assert_pair_exact_display(
        "issue_140_tab_crossing_hscroll_with_line_numbers_matches_gnu",
        &gnu,
        &neo,
    );
}

/// A double-width terminal glyph is another display item that can cross the
/// left boundary.  Keep this beside the tab case so the boundary contract is
/// defined by display columns rather than accidentally special-cased to tabs.
#[test]
fn issue_140_wide_glyph_crossing_hscroll_with_line_numbers_matches_gnu() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 160);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    eval_expression(
        &mut gnu,
        &mut neo,
        "(progn (erase-buffer) (setq truncate-lines t) (setq display-line-numbers t) \
         (insert \"界\" (make-string 300 ?x) 10) (goto-char (point-min)) nil)",
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(900));
    eval_expression(
        &mut gnu,
        &mut neo,
        "(progn (scroll-left 1) (redisplay) nil)",
    );
    read_both(&mut gnu, &mut neo, Duration::from_secs(1));

    let gh = window_hscroll(&mut gnu);
    let nh = window_hscroll(&mut neo);
    assert_eq!(gh, 1, "precondition: GNU manual hscroll must stick");
    assert_eq!(nh, gh, "Neomacs hscroll must match GNU");
    assert_pair_exact_display(
        "issue_140_wide_glyph_crossing_hscroll_with_line_numbers_matches_gnu",
        &gnu,
        &neo,
    );
}

#[test]
fn issue_140_ce_at_eob_no_newline_centers() {
    // 300 x's, NO trailing newline -> point at EOB -> GNU centers (text_cols/2).
    let (gh, nh, gc, nc) = ctrl_e_scenario(
        "issue_140_ce_at_eob_no_newline_centers",
        "(progn (erase-buffer) (setq truncate-lines t) \
         (insert (make-string 300 ?x)) (goto-char (point-min)) nil)",
    );
    assert_matches_gnu("EOB/centering", gh, nh, gc, nc);
}

#[test]
fn issue_140_ce_before_newline_targets_eol() {
    // 300 x's + a newline -> point before the newline -> GNU end-of-line (text_cols-4).
    let (gh, nh, gc, nc) = ctrl_e_scenario(
        "issue_140_ce_before_newline_targets_eol",
        "(progn (erase-buffer) (setq truncate-lines t) \
         (insert (make-string 300 ?x) 10) (goto-char (point-min)) nil)",
    );
    assert_matches_gnu("before-newline/EOL", gh, nh, gc, nc);
}

// ── F4/F5/F6: pixel-emission oracles (#985 r2) ─────────────────────────────

/// Read the integers out of a displayed `HSPX=<v>,<v>,...` results row.
///
/// The values live in a persistent buffer, not in the echo area: a message
/// emitted while `eval-expression` runs is cleared by the next command loop,
/// so an echo-area marker races the read.
fn marker_ints(s: &mut TuiSession) -> Vec<i64> {
    let rows = s.text_grid();
    for row in &rows {
        let Some(i) = row.find("HSPX=") else {
            continue;
        };
        let rest = &row[i + 5..];
        let end = rest.find(' ').unwrap_or(rest.len());
        return rest[..end]
            .split(',')
            .filter_map(|v| v.trim().parse::<i64>().ok())
            .collect();
    }
    Vec::new()
}

/// Evaluate EXPR on both editors, then read each one's `HSPX=` result row.
/// EXPR must end by switching to a results buffer and printing that row.
fn eval_marker_ints(
    gnu: &mut TuiSession,
    neo: &mut TuiSession,
    expr: &str,
) -> (Vec<i64>, Vec<i64>) {
    eval_expression(gnu, neo, expr);
    read_both(gnu, neo, Duration::from_millis(400));
    (marker_ints(gnu), marker_ints(neo))
}

/// F4: a TTY frame's hscrolled row must resolve its `display` space spec with
/// the SAME policy the renderer uses. GNU reads the spec's expression, not a
/// bare integer: `(space :align-to (11))`, `(space :align-to (+ 6 5))` and
/// `(space :width (8))` all produce pixel widths after `window_hscroll_limited`
/// (xdisp.c:3500-3501) and the row's `first_visible_x`. Neomacs used to accept
/// only a bare number here, so the row fell back to its column axis.
#[test]
fn issue_140_tty_hscroll_display_spec_resolves_pixels() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 160);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    // The lead's #24426 probe stimulus: a SHORT line whose third character
    // is a display space spec, point at EOL, window hscroll 2. GNU answers
    // x0=12 (unscrolled EOL), x=10 (hscrolled EOL) and posn-at-x-y 3 = 3;
    // the base build answered x=2 / 5 by resolving the spec from the column
    // axis. The four spec spellings must all agree with GNU.
    for (label, spec) in [
        ("list", "(space :align-to (11))"),
        ("expr", "(space :align-to (+ 6 5))"),
        ("width", "(space :width (8))"),
        ("bare", "(space :align-to 11)"),
    ] {
        let expr = format!(
            "(progn \
             (switch-to-buffer (get-buffer-create \"*hspx4-{label}*\")) \
             (erase-buffer) (fundamental-mode) (setq truncate-lines t) \
             (insert \"aa b\\nccccd\\n\") \
             (let ((o (make-overlay 3 4))) \
               (overlay-put o 'evaporate t) \
               (overlay-put o 'display '{spec})) \
             (goto-char (point-min)) (end-of-line) \
             (set-window-hscroll nil 0) \
             (redisplay t) (sit-for 0.1) (redisplay t) \
             (let ((x0 (car (posn-x-y (posn-at-point))))) \
               (setq auto-hscroll-mode t) \
               (set-window-hscroll nil 2) \
               (goto-char (point-min)) (end-of-line) \
               (redisplay t) (sit-for 0.1) (redisplay t) \
               (let ((vals (list x0 (window-hscroll) \
                                 (car (posn-x-y (posn-at-point))) \
                                 (posn-point (posn-at-x-y 3 0))))) \
                 (switch-to-buffer (get-buffer-create \"*hspx-out*\")) \
                 (erase-buffer) \
                 (insert (format \"HSPX=%s\" \
                                 (mapconcat (lambda (v) (format \"%S\" v)) vals \",\"))) \
                 (goto-char (point-min)) (redisplay t))) \
             (set-window-hscroll nil 0))"
        );
        let (g, n) = eval_marker_ints(&mut gnu, &mut neo, &expr);
        eprintln!("issue#140 [F4/{label}] GNU {g:?}  NEO {n:?}");
        assert!(
            !g.is_empty() && g.len() == n.len(),
            "[F4/{label}] both editors must answer every query: GNU {g:?} NEO {n:?}"
        );
        assert_eq!(
            n, g,
            "[F4/{label}] a hscrolled TTY row's display space spec must equal GNU's"
        );
    }
    eval_expression(
        &mut gnu,
        &mut neo,
        "(progn (set-window-hscroll nil 0) (setq auto-hscroll-mode t) nil)",
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(300));
}

/// F5: a TUI frame's vertical-motion on a buffer no window displays must run
/// the selected window's display iterator in PIXELS, exactly like GNU
/// (indent.c:2337-2346). With `(space :align-to (+ 6 5))` the second line's
/// stops are at pixels 0 and 11, so goals 9 and 10 answer the line start and
/// goals 11 and 12 answer the glyph after the stretched space.
#[test]
fn issue_140_tty_non_displayed_buffer_pixel_goal() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 160);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    let expr = "(progn \
        (let (res) \
          (with-temp-buffer \
            (insert \"aa b\\nccccd\\n\") \
            (put-text-property 3 4 'display '(space :align-to (+ 6 5))) \
            (put-text-property 6 10 'display '(space :align-to (+ 6 5))) \
            (dolist (c '(9 10 11 12)) \
              (goto-char 5) \
              (vertical-motion (cons c 1)) \
              (push (point) res))) \
          (switch-to-buffer (get-buffer-create \"*hspx-out*\")) \
          (erase-buffer) \
          (insert (format \"HSPX=%s\" \
                          (mapconcat #'number-to-string (nreverse res) \",\"))) \
          (goto-char (point-min)) (redisplay t)))";
    let (g, n) = eval_marker_ints(&mut gnu, &mut neo, expr);
    eprintln!("issue#140 [F5] GNU {g:?}  NEO {n:?}");
    assert!(!g.is_empty(), "[F5] GNU emitted no values");
    assert_eq!(
        n, g,
        "[F5] non-displayed buffer vertical-motion must match GNU in pixels"
    );
    assert_eq!(g, vec![6, 6, 10, 11], "[F5] GNU's own table changed");
}

/// F6: CUR-COL is the walk's start x (indent.c:2300-2304, 2468-2473). With
/// LINES = 0, a start at or before the goal keeps the iterator at point and
/// walks FORWARD, so `(vertical-motion '(3 . 0) nil 0)` from position 7
/// answers 10, not the line start.
#[test]
fn issue_140_tty_cur_col_starts_the_goal_walk() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 160);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    let expr = "(progn \
        (let ((work (get-buffer-create \"*hspx6*\")) res) \
          (switch-to-buffer work) \
          (erase-buffer) (fundamental-mode) (setq truncate-lines nil) \
          (insert \"abcdefghijklmnop\\nqrstuvwxyz\\n\") \
          (dolist (c '((7 3 0) (7 3 6) (7 3 nil) (7 10 2) (7 2 5))) \
            (goto-char (nth 0 c)) \
            (vertical-motion (cons (nth 1 c) 0) nil (nth 2 c)) \
            (push (point) res)) \
          (switch-to-buffer (get-buffer-create \"*hspx-out*\")) \
          (erase-buffer) \
          (insert (format \"HSPX=%s\" \
                          (mapconcat #'number-to-string (nreverse res) \",\"))) \
          (goto-char (point-min)) (redisplay t)))";
    let (g, n) = eval_marker_ints(&mut gnu, &mut neo, expr);
    eprintln!("issue#140 [F6] GNU {g:?}  NEO {n:?}");
    assert!(!g.is_empty(), "[F6] GNU emitted no values");
    // The lead's probe (review #24426) measured the first case as GNU 10 /
    // base 4; the remaining rows are compared against GNU directly.
    assert_eq!(g[0], 10, "[F6] GNU's CUR-COL answer changed");
    assert_eq!(n, g, "[F6] CUR-COL start-x semantics must match GNU");
}

/// H1 reset semantics (lead's `hscroll-reset2` probe): with a manual
/// `set-window-hscroll 2` on an `:align-to`-stretched short line, moving
/// point with C-e, `vertical-motion`, `forward-line` or C-n must leave the
/// same `window-hscroll`, point and window x as GNU. The default
/// `auto-hscroll-mode` t never takes GNU's current-line reset branch, so
/// the explicit hscroll survives (xdisp.c:16745-16770, 3074).
#[test]
fn issue_140_tty_hscroll_reset2_matches_gnu() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 160);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    for (tag, action) in [
        ("eol", "(goto-char (point-min)) (end-of-line)"),
        ("vm", "(vertical-motion (cons 4 1))"),
        ("forward-line", "(forward-line 1)"),
        (
            "c-n",
            "(setq temporary-goal-column nil) (call-interactively #'next-line)",
        ),
    ] {
        let expr = format!(
            "(progn \
             (switch-to-buffer (get-buffer-create \"*hspx-r2-{tag}*\")) \
             (erase-buffer) (fundamental-mode) (setq truncate-lines nil) \
             (insert \"aa b\\nccccd\\n\") \
             (let ((align (+ (* 10 (frame-char-width)) 1))) \
               (let ((o1 (make-overlay 3 4)) (o2 (make-overlay 6 10))) \
                 (overlay-put o1 'evaporate t) \
                 (overlay-put o1 'display (list 'space :align-to (list align))) \
                 (overlay-put o2 'evaporate t) \
                 (overlay-put o2 'display (list 'space :align-to (list align))))) \
             (goto-char (point-min)) \
             (redisplay t) (sit-for 0.1) (redisplay t) \
             (set-window-hscroll nil 2) (redisplay t) (sit-for 0.1) \
             {action} \
             (redisplay t) (sit-for 0.1) (redisplay t) \
             (let ((vals (delq nil (list (window-hscroll) (point) \
                                         (car (posn-x-y (posn-at-point))))))) \
               (switch-to-buffer (get-buffer-create \"*hspx-out*\")) \
               (erase-buffer) \
               (insert (format \"HSPX=%s\" \
                               (mapconcat #'number-to-string vals \",\"))) \
               (goto-char (point-min)) (redisplay t)))"
        );
        let (g, n) = eval_marker_ints(&mut gnu, &mut neo, &expr);
        eprintln!("issue#140 [reset2/{tag}] GNU {g:?}  NEO {n:?}");
        assert!(!g.is_empty(), "[reset2/{tag}] GNU emitted no values");
        assert_eq!(
            n, g,
            "[reset2/{tag}] manual hscroll must survive point motion like GNU"
        );
    }
}
