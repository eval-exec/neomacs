//! Issue #1530: backward scrolling across folded `invisible` sections (such as
//! Magit status diffs) must measure `scroll-conservatively`, `scroll-step`, and
//! `scroll-margin` in visible display rows rather than raw buffer newlines.

use std::path::Path;
use std::time::Duration;

use neomacs_tui_tests::TuiSession;
use neomacs_tui_tests::pair::{boot_pair, eval_expression_one};

fn backward_scroll_trace(
    scroll_conservatively: i64,
    scroll_margin: i64,
    scroll_step: i64,
    magit_minus_one_overlay: bool,
) -> (String, String) {
    let (mut gnu, mut neo) = boot_pair("");
    let dir = tempfile::tempdir().expect("temporary directory");
    let gnu_out = dir.path().join("issue-1530-gnu.out");
    let neo_out = dir.path().join("issue-1530-neomacs.out");
    let overlay_expr = if magit_minus_one_overlay {
        "(make-overlay (1- body-start) (1- (point)))"
    } else {
        "(make-overlay body-start (point))"
    };
    let form = |path: &Path| {
        let staging = path.with_extension("part");
        format!(
            r##"(let ((buffer (get-buffer-create "*issue-1530*")))
  (unwind-protect
      (progn
        (switch-to-buffer buffer)
        (erase-buffer)
        (setq-local scroll-conservatively {scroll_conservatively})
        (setq-local scroll-margin {scroll_margin})
        (setq-local scroll-step {scroll_step})
        (dotimes (h 5)
          (insert (format "Header line %d\n" h)))
        (dotimes (s 3)
          (insert (format "modified   include/a-%d.h\n" s))
          (let ((body-start (point)))
            (dotimes (l 25)
              (insert (format "  @@ folded a-%d line %02d @@\n" s l)))
            (overlay-put {overlay_expr} 'invisible t)))
        (insert "modified   include/crt.h\n")
        (let ((body-start (point)))
          (dotimes (l 25)
            (insert (format "  @@ folded crt line %02d @@\n" l)))
          (overlay-put {overlay_expr} 'invisible t))
        (insert "modified   include/ec2.h\n")
        (let ((ec2-start (point)))
          (dotimes (l 40)
            (insert (format "+ diff line %02d of ec2.h\n" l)))
          (goto-char ec2-start)
          (forward-line 8)
          (set-window-start (selected-window) (point) t)
          (forward-line 2))
        (redisplay t)
        (let ((trace nil))
          (dotimes (i 16)
            (previous-line 1)
            (redisplay t)
            (let* ((ws (window-start))
                   (top-line (save-excursion
                               (goto-char ws)
                               (while (and (< (point) (point-max)) (invisible-p (point)))
                                 (forward-char 1))
                               (buffer-substring-no-properties (point) (line-end-position)))))
              (push (list i (line-number-at-pos (point)) (line-number-at-pos ws) top-line) trace)))
          (with-temp-file {staging:?}
            (prin1 (nreverse trace) (current-buffer)))
          (rename-file {staging:?} {path:?} t)))
    (kill-buffer buffer)))"##,
            scroll_conservatively = scroll_conservatively,
            scroll_margin = scroll_margin,
            scroll_step = scroll_step,
            overlay_expr = overlay_expr,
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

fn published_result(session: &mut TuiSession, path: &Path, editor: &str) -> String {
    const DEADLINE: Duration = Duration::from_secs(120);
    if !path.exists() {
        session.read_until(DEADLINE, |_| path.exists());
    }
    std::fs::read_to_string(path).unwrap_or_else(|error| {
        panic!(
            "{editor} issue-1530 result at {}: {error}\n{}",
            path.display(),
            session.text_grid().join("\n")
        )
    })
}

#[test]
fn issue_1530_conservative_backward_scroll_across_invisible_folds_matches_gnu() {
    for magit_minus_one in [false, true] {
        let (gnu, neo) = backward_scroll_trace(10, 0, 0, magit_minus_one);
        assert_eq!(
            neo, gnu,
            "conservative backward scroll diverged from GNU (magit_minus_one={magit_minus_one})"
        );
    }
}

#[test]
fn issue_1530_scroll_margin_backward_scroll_across_invisible_folds_matches_gnu() {
    for magit_minus_one in [false, true] {
        let (gnu, neo) = backward_scroll_trace(101, 3, 0, magit_minus_one);
        assert_eq!(
            neo, gnu,
            "scroll-margin backward scroll diverged from GNU (magit_minus_one={magit_minus_one})"
        );
    }
}

#[test]
fn issue_1530_scroll_step_with_margin_across_invisible_folds_matches_gnu() {
    let (gnu, neo) = backward_scroll_trace(0, 3, 5, true);
    assert_eq!(
        neo, gnu,
        "scroll-step backward scroll with margin diverged from GNU"
    );
}
