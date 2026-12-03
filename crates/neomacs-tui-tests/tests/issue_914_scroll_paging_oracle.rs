#![cfg(unix)]
//! Issue #914: 40+40, burst, and 8/8/8/8 `-nw` paging parity against attested
//! GNU Emacs 31.1 (default, `display-line-numbers-mode`, and
//! `scroll-preserve-screen-position`), verifying `(window-start)`, `(point)`,
//! and `(posn-at-point)` match GNU cell-for-cell.

use std::time::Duration;

use neomacs_tui_tests::pair::{
    assert_pair_exact_display, boot_pair, eval_expression, read_both, resize_both, send_both_raw,
    wait_for_both,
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

/// Issue #914 key-repeat backlog parity (GNU `src/keyboard.c:2694-2721`, `:3424`):
/// A queued burst of 15 `scroll-down` commands arriving while a slow command
/// runs (`input_was_pending == false`) must run exactly GNU's one-shot
/// feedback redisplay (`pre0 = 1`), zero intermediate redisplays during the
/// remaining 14 queued commands (`pre_mid = 0`), one final `window-scroll-functions`
/// call (`win_scroll = 1`), and land on the exact same `window-start` and `point`.
#[test]
fn scroll_burst_914_redisplay_count_matches_gnu_on_tty() {
    use neomacs_tui_tests::HangCap;

    struct DirGuard(std::path::PathBuf);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let arm_dir = DirGuard(std::env::temp_dir().join(format!(
        "neomacs-914b-tty-arm-{}-{}",
        std::process::id(),
        neomacs_tui_tests::unique_nonce()
    )));
    std::fs::create_dir_all(&arm_dir.0).expect("create 914b arm dir");
    let arm_dir_el = arm_dir
        .0
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");

    let (mut gnu, mut neo) = boot_pair("");
    resize_both(&mut gnu, &mut neo, 40, 100);
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));

    let setup_form = format!(
        r##"(progn
              (when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))
              (setq ring-bell-function #'ignore visible-bell nil)
              (let ((buf (get-buffer-create "*scroll-burst-914-tty*")))
                (with-current-buffer buf
                  (erase-buffer)
                  (setq-local truncate-lines t font-lock-mode nil)
                  (dotimes (i 2500)
                    (insert (format "%08x * commit #%04d deterministic burst scroll probe\n"
                                    (+ #x10000000 (* i 2654435761)) i)))
                  (goto-char (point-max))
                  (forward-line -1)
                  (set-buffer-modified-p nil))
                (switch-to-buffer buf)
                (delete-other-windows)
                (recenter -1))
              (defvar neo-914b-arm-dir "{arm_dir_el}")
              (defvar neo-914b-active nil)
              (defvar neo-914b-cmds 0)
              (defvar neo-914b-pre0 0)
              (defvar neo-914b-pre-mid 0)
              (defvar neo-914b-scroll 0)
              (defun neo-914b-busy (ms)
                (let ((d (+ (float-time) (/ (float ms) 1000.0))))
                  (while (< (float-time) d))))
              (defun neo-914b-trigger ()
                (interactive)
                (setq neo-914b-active t neo-914b-cmds 0 neo-914b-pre0 0 neo-914b-pre-mid 0 neo-914b-scroll 0)
                (with-temp-file (format "%s/%d" neo-914b-arm-dir (emacs-pid))
                  (insert "ARMED\n"))
                (neo-914b-busy 200))
              (defun neo-914b-scroll-down ()
                (interactive)
                (setq neo-914b-cmds (1+ neo-914b-cmds))
                (neo-914b-busy 12)
                (scroll-down nil))
              (defun neo-914b-report ()
                (interactive)
                (let ((line (format "BURST-914-TTY cmds=%d pre0=%d pre_mid=%d win_scroll=%d wstart=%d pt=%d"
                                    neo-914b-cmds neo-914b-pre0 neo-914b-pre-mid neo-914b-scroll
                                    (window-start) (point))))
                  (switch-to-buffer (get-buffer-create "*scroll-burst-914-summary*"))
                  (erase-buffer)
                  (insert line "\n")
                  (goto-char (point-min))
                  (redisplay t)
                  (message "BURST-914-TTY-DONE")))
              (add-hook 'pre-redisplay-functions
                        (lambda (_w)
                          (when neo-914b-active
                            (cond ((= neo-914b-cmds 0) (setq neo-914b-pre0 (1+ neo-914b-pre0)))
                                  ((< neo-914b-cmds 15) (setq neo-914b-pre-mid (1+ neo-914b-pre-mid)))))))
              (add-hook 'window-scroll-functions
                        (lambda (_w _s)
                          (when neo-914b-active
                            (setq neo-914b-scroll (1+ neo-914b-scroll)))))
              (global-set-key (kbd "C-a") #'neo-914b-trigger)
              (global-set-key (kbd "C-b") #'neo-914b-scroll-down)
              (global-set-key (kbd "C-q") #'neo-914b-report)
              (redisplay t)
              (message "BURST-914-TTY-READY"))"##
    );
    eval_expression(&mut gnu, &mut neo, &setup_form);
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(15), |grid| {
        grid.iter().any(|line| line.contains("BURST-914-TTY-READY"))
    });

    // Send C-a alone first (so both read_char calls pop C-a with empty queue
    // -> input_was_pending = false), wait until both editors signal their arm
    // file inside the 200ms busy trigger, then inject all 15 C-b bytes in one
    // atomic write!
    send_both_raw(&mut gnu, &mut neo, b"\x01");
    {
        let cap = HangCap::from_secs(15);
        while !cap.is_expired() {
            let ready_count = std::fs::read_dir(&arm_dir.0)
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .filter(|entry| entry.metadata().is_ok_and(|m| m.len() > 0))
                        .count()
                })
                .unwrap_or(0);
            if ready_count >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            std::fs::read_dir(&arm_dir.0)
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .filter(|entry| entry.metadata().is_ok_and(|m| m.len() > 0))
                        .count()
                })
                .unwrap_or(0)
                >= 2,
            "timed out waiting for both editors to arm C-a busy trigger"
        );
    }
    send_both_raw(&mut gnu, &mut neo, &[0x02; 15]);
    read_both(&mut gnu, &mut neo, Duration::from_millis(800));
    send_both_raw(&mut gnu, &mut neo, b"\x11");

    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(15), |grid| {
        grid.iter().any(|line| line.contains("BURST-914-TTY-DONE"))
    });
    assert_pair_exact_display("issue-914-scroll-burst-40x100", &gnu, &neo);
}
