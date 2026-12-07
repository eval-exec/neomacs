;;; scroll-paging-914-oracle.el --- #914 40+40, burst, and 8/8/8/8 scroll parity -*- lexical-binding: t; -*-

;; Attested GNU 31.1 vs Neomacs oracle fixture for issue #914:
;; Verifies identical `(window-start)`, `(point)`, and `(posn-at-point)`
;; (point + actual-col-row) after:
;; - 40 scroll-up + 40 scroll-down with redisplay (default, display-line-numbers)
;; - 40 scroll-up + 40 scroll-down burst without redisplay (default, preserve=t)
;; - 8/8/8/8 burst ritual (default)
;; on the synthetic magit-status-like diff buffer (3,963 lines, 1,766 overlays,
;; 11 collapsed invisible sections, per-line diff faces).

(setq inhibit-startup-screen t
      create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)

(defun scroll914-emit (line)
  "Write LINE to stderr, then append it to NEOMACS_COMMIT_RESULT_FILE."
  (princ (concat line "\n") 'external-debugging-output)
  (let ((result-file (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (unless result-file (error "NEOMACS_COMMIT_RESULT_FILE is unset"))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat line "\n") nil result-file 'append 'silent))))

(defun scroll914-fail (err)
  (ignore-errors (scroll914-emit (format "COMMIT-EDITING-FAIL %S" err)))
  (kill-emacs 1))

(defun scroll914-make-buffer ()
  (let ((buf (get-buffer-create "*scroll-914-magit*")))
    (with-current-buffer buf
      (erase-buffer)
      (setq-local truncate-lines nil)
      (setq-local buffer-invisibility-spec '((magit-section . t) t))
      (setq-local font-lock-mode nil)
      (let ((face-sec '(:weight bold :foreground "#d7af5f" :background "#262626"))
            (face-hunk '(:foreground "#87afff" :background "#303048"))
            (face-add '(:foreground "#afffaf" :background "#204020"))
            (face-del '(:foreground "#ffafaf" :background "#402020"))
            (face-ref-add '(:foreground "#d7ffd7" :background "#2d662d" :weight bold))
            (face-ref-del '(:foreground "#ffd7d7" :background "#662d2d" :weight bold))
            (face-ctx '(:foreground "#c0c0c0")))
        (insert (propertize "Head:     main 6a83506213 synthetic magit diff oracle fixture\n" 'face face-sec))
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
    buf))

(defun scroll914-snapshot-state ()
  (let* ((ws (window-start))
         (pt (point))
         (p (posn-at-point)))
    (list ws pt (posn-point p) (posn-actual-col-row p))))

(defun scroll914-run-case (name line-nums preserve mode steps-seq)
  (display-line-numbers-mode (if line-nums 1 -1))
  (setq scroll-preserve-screen-position preserve)
  (setq last-command nil)
  (goto-char (point-min))
  (when preserve (forward-line 12))
  (set-window-start (selected-window) (point-min))
  (redisplay t)
  (let ((checkpoints nil))
    (dolist (phase steps-seq)
      (let ((dir (car phase))
            (count (cdr phase)))
        (dotimes (_ count)
          (condition-case nil
              (if (eq dir 'up)
                  (progn (scroll-up nil) (setq last-command 'scroll-up))
                (progn (scroll-down nil) (setq last-command 'scroll-down)))
            (end-of-buffer nil)
            (beginning-of-buffer nil))
          (when (eq mode 'redisplay-next-line)
            (condition-case nil (next-line 1) (end-of-buffer nil))
            (redisplay t))
          (when (eq mode 'redisplay)
            (redisplay)))
        (when (eq mode 'burst)
          (redisplay))
        (push (scroll914-snapshot-state) checkpoints)))
    (scroll914-emit
     (format "SCROLL-914 %s %S" name (nreverse checkpoints)))))

(set-frame-size (selected-frame) 100 40)
(switch-to-buffer (scroll914-make-buffer))
(delete-other-windows)
(redisplay t)

(run-at-time
 0.3 nil
 (lambda ()
   (condition-case err
       (progn
         (scroll914-run-case "default-redisplay-40x40" nil nil 'redisplay '((up . 40) (down . 40)))
         (scroll914-run-case "default-scroll-next-line-redisplay-40x40" nil nil 'redisplay-next-line '((up . 40) (down . 40)))
         (scroll914-run-case "default-burst-40x40" nil nil 'burst '((up . 40) (down . 40)))
         (scroll914-run-case "default-8x8x8x8-burst" nil nil 'burst '((up . 8) (down . 8) (up . 8) (down . 8)))
         (scroll914-run-case "linenum-redisplay-40x40" t nil 'redisplay '((up . 40) (down . 40)))
         (scroll914-run-case "preserve-burst-40x40" nil t 'burst '((up . 40) (down . 40)))
         (scroll914-emit "COMMIT-EDITING-PASS")
         (kill-emacs 0))
     (error (scroll914-fail err)))))
