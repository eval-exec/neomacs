#![cfg(unix)]

use std::time::Duration;

use neomacs_tui_tests::TuiSession;
use neomacs_tui_tests::pair::{boot_pair, eval_expression, wait_for_both};

#[test]
fn vertical_motion_across_after_strings_matches_gnu() {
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
             (dolist (suffix '("X\n" "X\nY\n"))
               (switch-to-buffer (generate-new-buffer "*after-string-at-buffer-start*"))
               (insert "AAA\nBBB\n")
               (overlay-put (make-overlay 1 1) 'after-string suffix)
               (goto-char (point-min))
               (redisplay t)
               (let ((motion (mapcan (lambda (rows)
                                       (goto-char (point-min))
                                       (list (vertical-motion rows) (point)))
                                     '(-1 -2 -3 0)))
                     (line-move-visual t))
                 (goto-char (point-min))
                 (push (list motion (condition-case err
                                        (progn (call-interactively #'previous-line) 'returned)
                                      (error (car err)))
                             (point))
                       results)))
             (dolist (case (list '(2 "X\nY\n")
                                 (list 4 (concat "\n" (string #x200b) " "))
                                 '(4 "prefix\npreview\n")
                                 '(4 "inline")))
               (switch-to-buffer (generate-new-buffer "*after-string-at-anchor*"))
               (insert "AAA\n\nBBB\n")
               (let ((anchor (car case)))
                 (overlay-put (make-overlay 1 anchor) 'after-string (cadr case))
                 (goto-char (point-min))
                 (redisplay t)
                 (push (mapcar (lambda (rows)
                                 (goto-char anchor)
                                 (list rows (vertical-motion rows) (point)))
                               '(-1 0 1 2))
                       results)
                 (push (mapcar (lambda (col)
                                 (goto-char anchor)
                                 (list col (vertical-motion (cons col 1)) (point)))
                               '(0 3 50))
                       results)))
             (switch-to-buffer (generate-new-buffer "*after-string-motion-results*"))
             (dolist (result (nreverse results))
               (insert (format "after-string-motion=%S\n" result)))
             (goto-char (point-min))
             (redisplay t))"#,
    );
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(5), |grid| {
        grid.iter().filter(|row| row.starts_with(PREFIX)).count() == 13
    })
    .require();
    let result = |session: &TuiSession| {
        session
            .text_grid()
            .into_iter()
            .filter_map(|row| row.trim_end().strip_prefix(PREFIX).map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let oracle = result(&gnu);
    assert_eq!(oracle.len(), 13, "GNU motion result rows: {oracle:?}");
    assert_eq!(
        &oracle[..5],
        [
            "(1 8 0 8 1 9 -1 1)",
            "(2 -2 1)",
            "(4 -2 1)",
            "((0 1 0 1 0 1 0 1) beginning-of-buffer 1)",
            "((0 1 0 1 0 1 0 1) beginning-of-buffer 1)",
        ]
    );
    assert_eq!(result(&neo), oracle);
}
