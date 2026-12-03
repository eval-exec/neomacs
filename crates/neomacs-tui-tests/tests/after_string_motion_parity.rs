#![cfg(unix)]

use std::time::Duration;

use neomacs_tui_tests::TuiSession;
use neomacs_tui_tests::pair::{boot_pair, eval_expression, wait_for_both};

#[test]
fn vertical_motion_across_interior_after_strings_matches_gnu() {
    const PREFIX: &str = "after-string-motion=";
    let (mut gnu, mut neo) = boot_pair("");
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(let ((results nil))
             (switch-to-buffer (generate-new-buffer "*preview-motion*"))
             (insert "\\[ x \\]\nnext line\nlast line\n")
             (overlay-put (make-overlay 1 8) 'after-string
                          (concat "\n" (string #x200b) " "))
             (goto-char 7)
             (redisplay t)
             (push (list (vertical-motion 1) (point)
                         (vertical-motion 0) (point)
                         (vertical-motion 1) (point)
                         (progn (goto-char 8) (vertical-motion -1)) (point))
                   results)
             (dolist (anchor '(2 4))
               (switch-to-buffer (generate-new-buffer "*after-string-at-window-start*"))
               (insert "AAA\n\nBBB\n")
               (overlay-put (make-overlay 1 anchor) 'after-string "X\nY\n")
               (goto-char anchor)
               (set-window-start nil anchor t)
               (redisplay t)
               (push (list (window-start) (vertical-motion -1) (point)) results))
             (switch-to-buffer (generate-new-buffer "*after-string-motion-results*"))
             (insert (format "after-string-motion=%S\n" (nreverse results)))
             (goto-char (point-min))
             (redisplay t))"#,
    );
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(5), |grid| {
        grid.iter().any(|row| row.starts_with(PREFIX))
    });
    let result = |session: &TuiSession| {
        session
            .text_grid()
            .into_iter()
            .find_map(|row| row.trim_end().strip_prefix(PREFIX).map(str::to_owned))
            .expect("motion result in the results buffer")
    };
    let oracle = result(&gnu);
    assert_eq!(oracle, "((1 8 0 8 1 9 -1 1) (2 -2 1) (4 -2 1))");
    assert_eq!(result(&neo), oracle);
}
