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

#[test]
fn scroll_preserve_always_before_string_and_vertical_motion_match_gnu() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 30, 80);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));

    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (switch-to-buffer (get-buffer-create "*preserve-x-tui*"))
             (erase-buffer)
             (dotimes (i 60)
               (let ((s (point)))
                 (insert (format "L%03d alpha beta gamma delta\n" (1+ i)))
                 (cond
                  ((= i 25)
                   (let ((ov (make-overlay s s)))
                     (overlay-put ov 'before-string "/*hint*/ ")))
                  ((= i 26)
                   (let ((ov (make-overlay (+ s 6) (+ s 6))))
                     (overlay-put ov 'before-string "/*mid*/ ")))
                  ((= i 27)
                   (let ((ov (make-overlay (+ s 6) (+ s 6))))
                     (overlay-put ov 'after-string "/*aft*/ ")))
                  ((= i 28)
                   (put-text-property s (+ s 28) 'line-prefix ">> ")))))
             (setq-local truncate-lines nil)
             (let (res)
               (let ((scroll-preserve-screen-position 'always) (scroll-margin 0))
                 (goto-char (point-min)) (forward-line 20) (set-window-start nil (point))
                 (forward-line 5) (redisplay t)
                 (scroll-down 1) (redisplay t)
                 (push (list 'down-bol-bs (window-start) (point) (current-column)) res))
               (let ((scroll-preserve-screen-position 'always) (scroll-margin 0))
                 (goto-char (point-min)) (forward-line 20) (set-window-start nil (point))
                 (forward-line 5) (redisplay t)
                 (scroll-up 1) (redisplay t)
                 (push (list 'up-bol-bs (window-start) (point) (current-column)) res))
               (let ((scroll-preserve-screen-position 'always) (scroll-margin 0))
                 (goto-char (point-min)) (forward-line 20) (set-window-start nil (point))
                 (forward-line 6) (forward-char 6) (redisplay t)
                 (scroll-down 1) (redisplay t)
                 (push (list 'down-mid-bs (window-start) (point) (current-column)) res))
               (let ((scroll-preserve-screen-position t) (scroll-margin 0))
                 (goto-char (point-min)) (forward-line 25) (set-window-start nil (point))
                 (redisplay t)
                 (scroll-up 1) (redisplay t)
                 (push (list 'up-t-offtop (window-start) (point) (current-column)) res))
               (let ((scroll-preserve-screen-position 'always) (scroll-margin 0))
                 (goto-char (point-min)) (forward-line 20) (set-window-start nil (point))
                 (forward-line 8) (redisplay t)
                 (scroll-down 1) (redisplay t)
                 (push (list 'down-line-prefix (window-start) (point) (current-column)) res))
               (let ((scroll-preserve-screen-position 'always) (scroll-margin 3))
                 (goto-char (point-min)) (forward-line 20) (set-window-start nil (point))
                 (forward-line 5) (redisplay t)
                 (scroll-down 1) (redisplay t)
                 (push (list 'down-always-m3 (window-start) (point) (current-column)) res))
               (let (vm-bs vm-as)
                 (dolist (col '(5 6 9 13 14 15))
                   (goto-char (point-min)) (forward-line 25)
                   (vertical-motion (cons col 1))
                   (push (cons col (point)) vm-bs)
                   (goto-char (point-min)) (forward-line 26)
                   (vertical-motion (cons col 1))
                   (push (cons col (point)) vm-as))
                 (push (cons 'vm-mid-bs (nreverse vm-bs)) res)
                 (push (cons 'vm-mid-as (nreverse vm-as)) res))
               (let ((line-move-visual t) (track-eol nil))
                 (goto-char (point-min)) (forward-line 20) (set-window-start nil (point))
                 (forward-line 5) (redisplay t)
                 (setq this-command 'next-line last-command nil temporary-goal-column 0)
                 (line-move-visual 1 t)
                 (push (list 'lmv-down (point) (current-column)) res))
               (switch-to-buffer (get-buffer-create "*preserve-x-summary*"))
               (erase-buffer)
               (dolist (row (nreverse res))
                 (insert (format "%S\n" row)))
               (goto-char (point-min))
               (redisplay t)
               (message "DONE")))"#,
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(1200));
    assert_pair_exact_display("preserve-x-before-string-class-30x80", &gnu, &neo);
}

/// GitHub #911: with `display-line-numbers` active and inline `before-string`
/// (inlay hint), `after-string`, or `line-prefix` overlays, `(posn-at-point P)`
/// x/col and `(posn-point (posn-at-x-y X Y))` (including blank space past EOL)
/// must match GNU 31.1 without adding a second line-number gutter width.
#[test]
fn display_line_numbers_inline_before_string_posn_and_eol_hit_match_gnu() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 30, 120);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (switch-to-buffer (get-buffer-create "*issue-911-lnum*"))
             (erase-buffer)
             (dotimes (i 20)
               (insert (format "    // comment line %d\n" (1+ i))))
             ;; Line 21: plain
             (insert "    let mut f: BTreeMap<i32, Vec<u64>> = std::collections::BTreeMap::new();\n")
             ;; Line 22: 3 inline before-string overlays
             (let ((l (point)))
               (insert "    let mut f: BTreeMap<i32, Vec<u64>> = std::collections::BTreeMap::new();\n")
               (dolist (spec `((,(+ l 24) "K: ") (,(+ l 29) "V: ") (,(+ l 33) "T: ")))
                 (let ((ov (make-overlay (car spec) (car spec))))
                   (overlay-put ov 'before-string (cadr spec)))))
             ;; Line 23: inline after-string overlay
             (let ((l (point)))
               (insert "    let mut f: BTreeMap<i32, Vec<u64>> = std::collections::BTreeMap::new();\n")
               (let ((ov (make-overlay (+ l 24) (+ l 24))))
                 (overlay-put ov 'after-string "A: ")))
             ;; Line 24: line-prefix string
             (let ((l (point)))
               (insert "    let mut f: BTreeMap<i32, Vec<u64>> = std::collections::BTreeMap::new();\n")
               (put-text-property l (point) 'line-prefix "LP: "))
             (setq-local display-line-numbers t)
             (setq-local truncate-lines nil)
             (goto-char (point-min))
             (set-window-start nil (point-min))
             (redisplay t)
             (let (rows)
               (dolist (ln '(21 22 23 24))
                 (goto-char (point-min))
                 (forward-line (1- ln))
                 (let* ((bol (line-beginning-position))
                        (eol (line-end-position))
                        (semi (1- eol))
                        (p-after1 (posn-at-point (+ bol 24)))
                        (p-after2 (posn-at-point (+ bol 29)))
                        (p-after3 (posn-at-point (+ bol 33)))
                        (p-semi (posn-at-point semi))
                        (p-eol (posn-at-point eol))
                        (x-semi (car (posn-x-y p-semi)))
                        (y (cdr (posn-x-y p-semi)))
                        (x-eol (car (posn-x-y p-eol))))
                   (push (list ln
                               :a1 (car (posn-actual-col-row p-after1))
                               :a2 (car (posn-actual-col-row p-after2))
                               :a3 (car (posn-actual-col-row p-after3))
                               :sx x-semi :sc (car (posn-actual-col-row p-semi))
                               :ex x-eol :ec (car (posn-actual-col-row p-eol))
                               :hs (posn-point (posn-at-x-y x-semi y))
                               :he (posn-point (posn-at-x-y x-eol y))
                               :hb (posn-point (posn-at-x-y (+ x-eol 4) y))
                               :h88 (and (= ln 22) (posn-point (posn-at-x-y 88 y)))
                               :h89 (and (= ln 22) (posn-point (posn-at-x-y 89 y))))
                         rows)))
               (switch-to-buffer (get-buffer-create "*issue-911-summary*"))
               (erase-buffer)
               (dolist (r (nreverse rows))
                 (insert (format "%S\n" r)))
               (goto-char (point-min))
               (redisplay t)
               (message "DONE")))"#,
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(1200));
    assert_pair_exact_display("issue-911-lnum-inline-overlays-30x120", &gnu, &neo);
}

#[test]
fn consecutive_scroll_up_down_preserve_goal_column_via_startup_scroll_command_property() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 30, 80);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));

    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (switch-to-buffer (get-buffer-create "*scroll-cmd-prop*"))
             (erase-buffer)
             (dotimes (i 60)
               (insert (if (= i 13) "x\n" "0123456789abcdefghij\n")))
             (setq-local truncate-lines nil)
             (goto-char (point-min))
             (forward-line 10)
             (set-window-start nil (point))
             (forward-line 2)
             (move-to-column 12)
             (redisplay t)
             (let ((scroll-preserve-screen-position 'always)
                   (scroll-margin 0)
                   (last-command nil)
                   trace)
               ;; Step 1: initial scroll-up onto the short line ("x\n")
               (scroll-up 1)
               (redisplay t)
               (push (list 'up-short (window-start) (point) (current-column)) trace)
               ;; Step 2: consecutive scroll-up with last-command='scroll-up must restore col 12
               (setq last-command 'scroll-up)
               (scroll-up 1)
               (redisplay t)
               (push (list 'up-long (window-start) (point) (current-column)) trace)
               ;; Step 3: consecutive scroll-down onto short line with last-command='scroll-down
               (setq last-command 'scroll-down)
               (scroll-down 1)
               (redisplay t)
               (push (list 'dn-short (window-start) (point) (current-column)) trace)
               ;; Step 4: consecutive scroll-down past short line must restore col 12
               (setq last-command 'scroll-down)
               (scroll-down 1)
               (redisplay t)
               (push (list 'dn-long (window-start) (point) (current-column)) trace)
               (switch-to-buffer (get-buffer-create "*scroll-cmd-prop-summary*"))
               (erase-buffer)
               (insert (format "PROPS=%S\n"
                               (list (get 'scroll-up 'scroll-command)
                                     (get 'scroll-down 'scroll-command))))
               (dolist (row (nreverse trace))
                 (insert (format "%S\n" row)))
               (goto-char (point-min))
               (redisplay t)
               (message "DONE")))"#,
    );
    read_both(&mut gnu, &mut neo, Duration::from_millis(1200));
    assert_pair_exact_display("scroll-command-prop-goal-col-30x80", &gnu, &neo);
}
