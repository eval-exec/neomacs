#![cfg(unix)]
//! Issue #914: 40+40, burst, and 8/8/8/8 `-nw` paging parity against attested
//! GNU Emacs 31.1 (default, `display-line-numbers-mode`, and
//! `scroll-preserve-screen-position`), verifying `(window-start)`, `(point)`,
//! and `(posn-at-point)` match GNU cell-for-cell.

use std::time::Duration;

use neomacs_tui_tests::pair::{
    assert_pair_exact_display, boot_pair, eval_expression, read_both, resize_both, wait_for_both,
};

#[test]
fn scroll_paging_914_40x40_burst_and_8x8x8x8_match_gnu_on_tty() {
    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 100);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));

    eval_expression(
        &mut gnu,
        &mut neo,
        r##"(progn
             (let ((buf (get-buffer-create "*scroll-914-tty*")))
               (with-current-buffer buf
                 (erase-buffer)
                 (setq-local truncate-lines nil)
                 (setq-local buffer-invisibility-spec '((magit-section . t) t))
                 (setq-local font-lock-mode nil)
                 (let ((face-sec '(:weight bold :foreground "#d7af5f"))
                       (face-hunk '(:foreground "#87afff"))
                       (face-add '(:foreground "#afffaf"))
                       (face-del '(:foreground "#ffafaf"))
                       (face-ref-add '(:foreground "#d7ffd7" :weight bold))
                       (face-ref-del '(:foreground "#ffd7d7" :weight bold))
                       (face-ctx '(:foreground "#c0c0c0")))
                   (insert (propertize "Head:     main 6a83506213 synthetic magit diff tty oracle\n" 'face face-sec))
                   (insert (propertize "Unstaged changes (45)\n\n" 'face face-sec))
                   (dotimes (file-idx 45)
                     (let ((file-start (point))
                           (collapsed (= (mod file-idx 4) 2)))
                       (insert (propertize
                                (format "modified   crates/neovm-display/src/module_%02d/component_%02d.rs\n"
                                        file-idx (mod (* file-idx 7) 19))
                                'face face-sec))
                       (let ((body-start (point)))
                         (dotimes (hunk-idx 3)
                           (let ((hunk-start (point))
                                 (base-line (+ 100 (* hunk-idx 45) (* file-idx 3))))
                             (insert (propertize
                                      (format "@@ -%d,28 +%d,30 @@ fn layout_window_rows_%02d_%d(ctx: &mut Context, frame: FrameId) -> Result<bool>\n"
                                              base-line base-line file-idx hunk-idx)
                                      'face face-hunk))
                             (dotimes (line-idx 28)
                               (let* ((kind (mod (+ line-idx hunk-idx) 5))
                                      (lstart (point)))
                                 (cond
                                  ((= kind 1)
                                   (let ((s (format "-    let old_metric_%02d = window.compute_row_span(frame_id, row_%02d, offset_%03d);\n"
                                                    line-idx hunk-idx (+ base-line line-idx))))
                                     (insert (propertize s 'face face-del))
                                     (let ((ov (make-overlay (+ lstart 9) (+ lstart 22))))
                                       (overlay-put ov 'face face-ref-del))))
                                  ((= kind 2)
                                   (let ((s (format "+    let new_metric_%02d = window.compute_row_span_cached(frame_id, row_%02d, offset_%03d, flags);\n"
                                                    line-idx hunk-idx (+ base-line line-idx))))
                                     (insert (propertize s 'face face-add))
                                     (let ((ov (make-overlay (+ lstart 9) (+ lstart 22))))
                                       (overlay-put ov 'face face-ref-add))))
                                  (t
                                   (insert (propertize
                                            (format "     let row_state_%02d = snapshot.row_geometry_at(frame_id, window_id, %d, %d);\n"
                                                    line-idx file-idx (+ base-line line-idx))
                                            'face face-ctx))))))
                             (let ((hov (make-overlay hunk-start (point))))
                               (overlay-put hov 'magit-hunk t)
                               (overlay-put hov 'evaporate t))))
                         (when collapsed
                           (let ((iov (make-overlay (max (point-min) (1- body-start)) (point))))
                             (overlay-put iov 'invisible 'magit-section)
                             (overlay-put iov 'magit-collapsed t))))
                       (let ((fov (make-overlay file-start (point))))
                         (overlay-put fov 'magit-file file-idx)
                         (overlay-put fov 'evaporate t)))))
                 (goto-char (point-min))
                 (set-buffer-modified-p nil))
               (switch-to-buffer buf)
               (delete-other-windows)
               (let ((snap (lambda ()
                             (let ((p (posn-at-point)))
                               (list (window-start) (point) (posn-point p) (posn-actual-col-row p)))))
                     (results nil))
                 (dolist (spec '(("def-redisp-40x40" nil nil redisplay ((up . 40) (down . 40)))
                                 ("def-burst-40x40"  nil nil burst     ((up . 40) (down . 40)))
                                 ("def-8x8x8x8"      nil nil burst     ((up . 8) (down . 8) (up . 8) (down . 8)))
                                 ("lnum-redisp-40"   t   nil redisplay ((up . 40) (down . 40)))
                                 ("pres-burst-40"    nil t   burst     ((up . 40) (down . 40)))))
                   (let ((name (nth 0 spec))
                         (lnum (nth 1 spec))
                         (pres (nth 2 spec))
                         (mode (nth 3 spec))
                         (seq  (nth 4 spec))
                         (cps  nil))
                     (display-line-numbers-mode (if lnum 1 -1))
                     (setq scroll-preserve-screen-position pres
                           last-command nil)
                     (goto-char (point-min))
                     (when pres (forward-line 12))
                     (set-window-start (selected-window) (point-min))
                     (redisplay t)
                     (dolist (phase seq)
                       (let ((dir (car phase))
                             (cnt (cdr phase)))
                         (dotimes (_ cnt)
                           (condition-case nil
                               (if (eq dir 'up)
                                   (progn (scroll-up nil) (setq last-command 'scroll-up))
                                 (progn (scroll-down nil) (setq last-command 'scroll-down)))
                             (end-of-buffer nil)
                             (beginning-of-buffer nil))
                           (when (eq mode 'redisplay)
                             (redisplay)))
                         (when (eq mode 'burst)
                           (redisplay))
                         (push (funcall snap) cps)))
                     (push (format "%s: %S" name (nreverse cps)) results)))
                 (switch-to-buffer (get-buffer-create "*scroll-914-summary*"))
                 (erase-buffer)
                 (dolist (line (nreverse results))
                   (insert line "\n"))
                 (goto-char (point-min))
                 (redisplay t)
                 (message "SCROLL-914-TTY-DONE"))))"##,
    );
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(30), |grid| {
        grid.iter().any(|line| line.contains("SCROLL-914-TTY-DONE"))
    });
    assert_pair_exact_display("issue-914-scroll-paging-40x100", &gnu, &neo);
}
