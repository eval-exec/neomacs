//! `forward-line` through wrapped lines with the default scroll settings.
//!
//! With `scroll-conservatively` and `scroll-step` 0, GNU `redisplay_window`
//! recenters a point that left the window (`recenter:`, src/xdisp.c:21128)
//! by moving back half the window's DISPLAY height from point
//! (`move_it_vertically_backward`, src/xdisp.c:21223). Point lands mid-window,
//! so walking down 520-character lines changes `window-start` once per half
//! window, not on every motion.
//!
//! The oracle counts `window-start` changes over 200 `forward-line` motions,
//! each followed by `redisplay`.

use std::path::Path;
use std::time::Duration;

use neomacs_tui_tests::TuiSession;
use neomacs_tui_tests::pair::{boot_pair, eval_expression_one};

fn window_start_changes(line_chars: usize) -> (String, String) {
    let (mut gnu, mut neo) = boot_pair("");
    let dir = tempfile::tempdir().expect("temporary directory");
    let gnu_out = dir.path().join("wrapped-recenter-gnu.out");
    let neo_out = dir.path().join("wrapped-recenter-neomacs.out");
    // The result is staged under another name and published by rename, so
    // the file exists only once it is complete.
    let form = |path: &Path| {
        let staging = path.with_extension("part");
        format!(
            r##"(let ((buffer (get-buffer-create "*wrapped-recenter*")))
  (unwind-protect
      (progn
        (switch-to-buffer buffer)
        (erase-buffer)
        (dotimes (_ 400) (insert (make-string {line_chars} ?x) "\n"))
        (goto-char (point-min))
        (setq-local scroll-conservatively 0)
        (setq-local scroll-step 0)
        (setq-local scroll-margin 0)
        (setq-local truncate-lines nil)
        (set-window-start nil (point-min) t)
        (redisplay t)
        (let ((height (window-text-height))
              (start (window-start))
              (changes 0))
          (dotimes (_ 200)
            (forward-line 1)
            (redisplay t)
            (unless (= (window-start) start)
              (setq changes (1+ changes) start (window-start))))
          (with-temp-file {staging:?}
            (prin1 (list height changes) (current-buffer)))
          (rename-file {staging:?} {path:?} t)))
    (kill-buffer buffer)))"##,
            line_chars = line_chars,
            staging = staging,
            path = path
        )
    };
    eval_expression_one(&mut gnu, &form(&gnu_out));
    eval_expression_one(&mut neo, &form(&neo_out));
    (
        published_result(&mut gnu, &gnu_out, "GNU"),
        published_result(&mut neo, &neo_out, "Neomacs"),
    )
}

/// Read EDITOR's result file once the form has published it.
///
/// `eval_expression_one` returns when the `M-:` prompt leaves the screen,
/// while the motions may still be running; the published file is the
/// completion signal.
fn published_result(session: &mut TuiSession, path: &Path, editor: &str) -> String {
    const DEADLINE: Duration = Duration::from_secs(120);
    if !path.exists() {
        session.read_until(DEADLINE, |_| path.exists());
    }
    std::fs::read_to_string(path).unwrap_or_else(|error| {
        panic!(
            "{editor} wrapped-line recenter result at {}: {error}\n{}",
            path.display(),
            session.text_grid().join("\n")
        )
    })
}

/// `(HEIGHT CHANGES)` as printed by the form.
fn parse(text: &str) -> (i64, i64) {
    let fields: Vec<i64> = text
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split_whitespace()
        .map(|field| field.parse().expect("integer field"))
        .collect();
    match fields.as_slice() {
        [height, changes] => (*height, *changes),
        _ => panic!("expected (HEIGHT CHANGES), got {text:?}"),
    }
}

#[test]
fn forward_line_through_wrapped_lines_changes_window_start_like_gnu() {
    let (gnu, neo) = window_start_changes(520);
    let (gnu_height, gnu_changes) = parse(&gnu);
    let (neo_height, neo_changes) = parse(&neo);
    assert_eq!(
        neo_height, gnu_height,
        "both editors run in the same PTY, so their text heights must agree"
    );
    assert_eq!(
        neo_changes, gnu_changes,
        "200 forward-line motions through 520-character lines in a \
         {gnu_height}-row window: window-start changes, Neomacs vs GNU"
    );
}

#[test]
fn forward_line_through_two_row_wrapped_lines_changes_window_start_like_gnu() {
    // Two-row wrapped lines in an odd-height PTY (120 cols -> 180-char lines
    // wrap across 2 rows; 47 text rows is odd): a speculative buffer-line
    // recenter would advance past window-start and still land point on the
    // bottom row, rescrolling on every keystroke.
    let (gnu, neo) = window_start_changes(180);
    let (gnu_height, gnu_changes) = parse(&gnu);
    let (neo_height, neo_changes) = parse(&neo);
    assert_eq!(
        neo_height, gnu_height,
        "both editors run in the same PTY, so their text heights must agree"
    );
    assert_eq!(
        neo_changes, gnu_changes,
        "200 forward-line motions through 180-character (2-row wrapped) lines in a \
         {gnu_height}-row window: window-start changes, Neomacs vs GNU"
    );
}

/// Recenter when the row half a window above point is inside before-string
/// rows at the window start.
///
/// GNU `recenter:` moves back half the window's display height from point
/// (`move_it_vertically_backward`, src/xdisp.c:21219), counting the rows a
/// before-string occupies. Here that row is one of the string rows, which
/// offer no buffer position past the start, so the layout cannot take a
/// row's resume position and places the start by display motion from point.
/// The form prints `(HEIGHT STRING-ROWS WINDOW-START POINT-ROW)`.
fn before_string_recenter() -> (String, String) {
    let (mut gnu, mut neo) = boot_pair("");
    let dir = tempfile::tempdir().expect("temporary directory");
    let gnu_out = dir.path().join("before-string-recenter-gnu.out");
    let neo_out = dir.path().join("before-string-recenter-neomacs.out");
    let form = |path: &Path| {
        let staging = path.with_extension("part");
        format!(
            r##"(let ((buffer (get-buffer-create "*before-string-recenter*")))
  (unwind-protect
      (progn
        (switch-to-buffer buffer)
        (erase-buffer)
        (dotimes (_ 400) (insert "x\n"))
        (setq-local scroll-conservatively 0)
        (setq-local scroll-step 0)
        (setq-local scroll-margin 3)
        (let* ((height (window-text-height))
               (strings (- height 6)))
          (overlay-put (make-overlay 1 2) 'before-string
                       (apply #'concat (make-list strings "s\n")))
          (goto-char (point-min))
          (set-window-start nil (point-min) t)
          (redisplay t)
          ;; Point on the window's second-to-last row, inside the bottom
          ;; scroll margin: buffer line (HEIGHT - STRINGS - 2) follows the
          ;; STRINGS string rows.
          (goto-char (point-min))
          (forward-line (- height strings 2))
          (redisplay t)
          (with-temp-file {staging:?}
            (prin1 (list height strings (window-start)
                         (cdr (posn-col-row (posn-at-point))))
                   (current-buffer)))
          (rename-file {staging:?} {path:?} t)))
    (kill-buffer buffer)))"##,
            staging = staging,
            path = path
        )
    };
    eval_expression_one(&mut gnu, &form(&gnu_out));
    eval_expression_one(&mut neo, &form(&neo_out));
    (
        published_result(&mut gnu, &gnu_out, "GNU"),
        published_result(&mut neo, &neo_out, "Neomacs"),
    )
}

/// `(HEIGHT STRING-ROWS WINDOW-START POINT-ROW)` as printed by the form.
fn parse_before_string(text: &str) -> [i64; 4] {
    let fields: Vec<i64> = text
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split_whitespace()
        .map(|field| field.parse().expect("integer field"))
        .collect();
    fields.try_into().unwrap_or_else(|_| {
        panic!("expected (HEIGHT STRING-ROWS WINDOW-START POINT-ROW), got {text:?}")
    })
}

/// The start is GNU's, and point stays on the screen. Where GNU then puts
/// point inside the window (its row) is not pinned here: Neomacs leaves it
/// on its row in the bottom margin, GNU moves it up.
#[test]
fn recenter_with_its_target_row_inside_a_before_string_keeps_gnus_start() {
    let (gnu, neo) = before_string_recenter();
    let [gnu_height, gnu_strings, gnu_start, _] = parse_before_string(&gnu);
    let [neo_height, neo_strings, neo_start, neo_row] = parse_before_string(&neo);
    assert_eq!(
        (neo_height, neo_strings),
        (gnu_height, gnu_strings),
        "both editors run in the same PTY with the same before-string"
    );
    assert_eq!(
        neo_start, gnu_start,
        "window-start after point enters the bottom scroll margin below a \
         {gnu_strings}-row before-string, Neomacs {neo} vs GNU {gnu}"
    );
    assert!(
        (0..neo_height).contains(&neo_row),
        "point must stay in the window: {neo}"
    );
}

fn wrapped_scroll_trace(
    scroll_conservatively: i64,
    scroll_margin: i64,
    scroll_step: i64,
    word_wrap: bool,
    backward: bool,
) -> (String, String) {
    let (mut gnu, mut neo) = boot_pair("");
    let dir = tempfile::tempdir().expect("temporary directory");
    let gnu_out = dir.path().join("wrapped-scroll-gnu.out");
    let neo_out = dir.path().join("wrapped-scroll-neomacs.out");
    let insert_expr = if word_wrap {
        r#"(insert (format "L%03d " i) (mapconcat #'identity (make-list 30 "word123") " ") "\n")"#
    } else {
        r#"(insert (format "L%03d " i) (make-string 180 ?x) "\n")"#
    };
    let word_wrap_val = if word_wrap { "t" } else { "nil" };
    let (setup_motion, step_count_expr, step_delta) = if backward {
        (
            "(goto-char (point-min)) (forward-line 30) (set-window-start nil (point) t) (forward-line 2)",
            "12",
            -1,
        )
    } else {
        (
            "(goto-char (point-min)) (set-window-start nil (point) t)",
            "(+ (window-text-height) 14)",
            1,
        )
    };
    let form = |path: &Path| {
        let staging = path.with_extension("part");
        format!(
            r##"(let ((buffer (get-buffer-create "*wrapped-scroll*")))
  (unwind-protect
      (progn
        (switch-to-buffer buffer)
        (erase-buffer)
        (dotimes (i 80) {insert_expr})
        (setq-local truncate-lines nil)
        (setq-local word-wrap {word_wrap_val})
        (setq-local scroll-conservatively {scroll_conservatively})
        (setq-local scroll-margin {scroll_margin})
        (setq-local scroll-step {scroll_step})
        {setup_motion}
        (redisplay t)
        (let ((trace (list (list 0 (point) (window-start))))
              (steps {step_count_expr}))
          (dotimes (step steps)
            (vertical-motion {step_delta})
            (redisplay t)
            (push (list (1+ step) (point) (window-start)) trace))
          (with-temp-file {staging:?}
            (prin1 (nreverse trace) (current-buffer)))
          (rename-file {staging:?} {path:?} t)))
    (kill-buffer buffer)))"##,
            insert_expr = insert_expr,
            word_wrap_val = word_wrap_val,
            scroll_conservatively = scroll_conservatively,
            scroll_margin = scroll_margin,
            scroll_step = scroll_step,
            setup_motion = setup_motion,
            step_count_expr = step_count_expr,
            step_delta = step_delta,
            staging = staging,
            path = path,
        )
    };
    eval_expression_one(&mut gnu, &form(&gnu_out));
    eval_expression_one(&mut neo, &form(&neo_out));
    (
        published_result(&mut gnu, &gnu_out, "GNU"),
        published_result(&mut neo, &neo_out, "Neomacs"),
    )
}

/// Extract the `window-start` values from a trace of `((STEP PT START) ...)`.
fn trace_window_starts(trace: &str) -> Vec<i64> {
    trace
        .split('(')
        .filter_map(|chunk| {
            let fields: Vec<i64> = chunk
                .trim_end_matches([')', ' ', '\n', '\r'])
                .split_whitespace()
                .filter_map(|tok| tok.parse::<i64>().ok())
                .collect();
            (fields.len() == 3).then(|| fields[2])
        })
        .collect()
}

#[test]
fn backward_scroll_through_wrapped_lines_matches_gnu() {
    for (label, sc, sm, ss, word_wrap) in [
        ("conservative", 10, 0, 0, false),
        ("scroll-margin", 101, 3, 0, false),
        ("scroll-step", 0, 0, 2, false),
        ("word-wrap+margin", 10, 2, 0, true),
    ] {
        let (gnu, neo) = wrapped_scroll_trace(sc, sm, ss, word_wrap, true);
        let starts = trace_window_starts(&gnu);
        assert!(
            starts
                .first()
                .zip(starts.last())
                .is_some_and(|(a, b)| b < a),
            "backward test ({label}) must actually scroll window-start backward: {gnu}"
        );
        assert_eq!(
            neo, gnu,
            "backward wrapped-line scrolling ({label}: sc={sc}, sm={sm}, ss={ss}, word_wrap={word_wrap}) diverged from GNU"
        );
    }
}

#[test]
fn forward_scroll_through_wrapped_lines_matches_gnu() {
    for (label, sc, sm, ss, word_wrap) in [
        ("conservative", 10, 0, 0, false),
        ("scroll-margin", 101, 3, 0, false),
        ("scroll-step", 0, 0, 2, false),
        ("word-wrap", 10, 0, 0, true),
    ] {
        let (gnu, neo) = wrapped_scroll_trace(sc, sm, ss, word_wrap, false);
        let starts = trace_window_starts(&gnu);
        assert!(
            starts
                .first()
                .zip(starts.last())
                .is_some_and(|(a, b)| b > a),
            "forward test ({label}) must actually scroll window-start forward: {gnu}"
        );
        assert_eq!(
            neo, gnu,
            "forward wrapped-line scrolling ({label}: sc={sc}, sm={sm}, ss={ss}, word_wrap={word_wrap}) diverged from GNU"
        );
    }
}
