#![cfg(unix)]
//! Issue #909: consecutive one-line `(scroll-up 1)` / `(scroll-down 1)` must
//! match GNU Emacs 31.1 cell-for-cell (including `(window-start)`, `(point)`,
//! wrapped lines, `before-string` overlays, and `scroll-preserve-screen-position`)
//! across incremental scroll-replay redisplays.

use std::time::Duration;

use neomacs_tui_tests::pair::{
    assert_pair_exact_display, boot_pair, eval_expression, read_both, resize_both,
};

#[test]
fn one_line_scroll_up_down_with_before_string_overlays_matches_gnu() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 36, 80);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));

    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (switch-to-buffer (get-buffer-create "*issue-909-overlays*"))
             (erase-buffer)
             (dotimes (i 120)
               (let ((s (point)))
                 (insert (format "L%03d %s\n"
                                 (1+ i)
                                 (if (= (mod i 7) 0)
                                     (make-string 86 ?w)
                                   "alpha beta gamma delta")))
                 (when (= (mod i 5) 0)
                   (let ((ov (make-overlay s s)))
                     (overlay-put ov 'before-string ";; overlay banner\n")))))
             (setq-local truncate-lines nil)
             (goto-char (point-min))
             (forward-line 20)
             (set-window-start nil (point))
             (forward-line 3)
             (redisplay t)
             (let (up-trace)
               (dotimes (_ 5)
                 (scroll-up 1)
                 (redisplay t)
                 (push (cons (window-start) (point)) up-trace))
               (message "UP=%S" (nreverse up-trace))))"#,
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(800));
    assert_pair_exact_display("issue-909-scroll-up-overlays-36x80", &gnu, &neo);

    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(let (down-trace)
             (dotimes (_ 6)
               (scroll-down 1)
               (redisplay t)
               (push (cons (window-start) (point)) down-trace))
             (message "DN=%S" (nreverse down-trace)))"#,
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(800));
    assert_pair_exact_display("issue-909-scroll-down-overlays-36x80", &gnu, &neo);
}

#[test]
fn one_line_scroll_preserve_screen_position_and_wrapped_lines_match_gnu() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 36, 80);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));

    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (switch-to-buffer (get-buffer-create "*issue-909-policy*"))
             (erase-buffer)
             (dotimes (i 120)
               (insert (format "row %03d: %s\n"
                               (1+ i)
                               (if (= (mod i 6) 0)
                                   (make-string 84 ?x)
                                 "plain body text"))))
             (setq-local truncate-lines nil)
             (let ((run-policy
                    (lambda (preserve margin)
                      (let ((scroll-preserve-screen-position preserve)
                            (scroll-margin margin)
                            (res nil))
                        (goto-char (point-min))
                        (forward-line 25)
                        (set-window-start nil (point))
                        (forward-line 2)
                        (redisplay t)
                        (dolist (step '(1 1 1 -1 -1 -1 2 -2))
                          (if (> step 0)
                              (scroll-up step)
                            (scroll-down (- step)))
                          (redisplay t)
                          (push (cons (window-start) (point)) res))
                        (nreverse res)))))
               (let ((summary
                      (list (funcall run-policy nil 0)
                            (funcall run-policy t 0))))
                 (switch-to-buffer (get-buffer-create "*issue-909-summary*"))
                 (erase-buffer)
                 (dolist (row summary)
                   (insert (format "%S\n" row)))
                 (goto-char (point-min))
                 (redisplay t)
                 (message "DONE"))))"#,
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(1200));
    assert_pair_exact_display("issue-909-scroll-policies-36x80", &gnu, &neo);
}
