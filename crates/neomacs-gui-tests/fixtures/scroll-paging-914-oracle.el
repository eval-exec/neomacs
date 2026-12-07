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
            (redisplay t)
            (push (cons (window-start) (point)) checkpoints))
          (when (eq mode 'redisplay)
            (redisplay)))
        (when (eq mode 'burst)
          (redisplay))
        (push (scroll914-snapshot-state) checkpoints)))
    (scroll914-emit
     (format "SCROLL-914 %s %S" name (nreverse checkpoints)))))

(defun scroll914-run-force-start-edge-cases ()
  "Live GNU 31.1 parity rows for #21172 force_start branches:
header-line/tab-line origin, partially visible last row, scroll-margin (top and
bottom), and short-buffer ends_at_zv_p."
  (let ((buf (get-buffer-create "*scroll-914-force-start*")))
    (switch-to-buffer buf)
    (delete-other-windows)
    (display-line-numbers-mode -1)
    (setq scroll-preserve-screen-position nil)

    ;; Case 7: header-line, header+tab-line, and 3x tall header-line origin.
    (erase-buffer)
    (dotimes (i 200) (insert (format "line-%03d-abcdef\n" i)))
    (setq-local mode-line-format nil)
    (setq-local scroll-margin 0)
    (let ((hdr-results nil))
      (setq-local header-line-format "h")
      (setq-local tab-line-format nil)
      (redisplay t)
      (goto-char 2500)
      (set-window-start nil 1)
      (redisplay t)
      (push (list 'hdr-only (window-start) (point) (line-number-at-pos (point))) hdr-results)

      (setq-local header-line-format "h")
      (setq-local tab-line-format "t")
      (redisplay t)
      (goto-char 2500)
      (set-window-start nil 1)
      (redisplay t)
      (push (list 'hdr-and-tab (window-start) (point) (line-number-at-pos (point))) hdr-results)

      (setq-local tab-line-format nil)
      (setq-local header-line-format (propertize "H" 'face '(:height 3.0)))
      (redisplay t)
      (goto-char 2500)
      (set-window-start nil 1)
      (redisplay t)
      (push (list 'hdr-3x (window-start) (point) (line-number-at-pos (point))) hdr-results)

      (scroll914-emit
       (format "SCROLL-914 force-start-header-and-tab-line %S" (nreverse hdr-results))))

    ;; Case 8: point on a partially visible last row under force_start.
    (erase-buffer)
    (dotimes (i 120)
      (if (= i 0)
          (insert (propertize (format "line-%03d-tall\n" i) 'face '(:height 1.4)))
        (insert (format "line-%03d-abcdef\n" i))))
    (setq-local header-line-format nil)
    (setq-local tab-line-format nil)
    (setq-local scroll-margin 0)
    (goto-char (point-min))
    (set-window-start nil (point-min))
    (redisplay t)
    (let* ((we (window-end nil t))
           (partial-pt (save-excursion (goto-char we) (forward-line -1) (point))))
      (goto-char partial-pt)
      (set-window-start nil (point-min))
      (redisplay t)
      (scroll914-emit
       (format "SCROLL-914 force-start-partial-last-row %S"
               (list (window-start) (point) (line-number-at-pos (point))))))

    ;; Case 9: scroll-margin=3 (bottom M-v+C-n and top margin) + short ZV buffers.
    (erase-buffer)
    (dotimes (i 200) (insert (format "line-%03d-abcdef\n" i)))
    (setq-local scroll-margin 3)
    (goto-char (point-min))
    (set-window-start nil (point-min))
    (redisplay t)
    (dotimes (_ 3) (scroll-up nil) (setq last-command 'scroll-up) (redisplay t))
    (scroll-down nil) (setq last-command 'scroll-down)
    (next-line 1)
    (redisplay t)
    (let ((bottom-res (list 'bottom (window-start) (point) (line-number-at-pos (window-start))))
          top-res zv-nl zv-nonl)
      (goto-char (point-min))
      (forward-line 50)
      (set-window-start nil (point))
      (forward-line 1)
      (redisplay t)
      (setq top-res (list 'top (window-start) (point) (line-number-at-pos (window-start))))

      (erase-buffer)
      (setq-local scroll-margin 0)
      (insert "a\nb\nc\n")
      (goto-char 1)
      (set-window-start nil 5)
      (redisplay t)
      (setq zv-nl (list 'zv-nl (window-start) (point)))

      (erase-buffer)
      (insert "a\nb\nc")
      (goto-char 1)
      (set-window-start nil 5)
      (redisplay t)
      (setq zv-nonl (list 'zv-nonl (window-start) (point)))

      (scroll914-emit
       (format "SCROLL-914 force-start-scroll-margin-and-zv %S"
               (list bottom-res top-res zv-nl zv-nonl))))))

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
         (scroll914-run-force-start-edge-cases)
         (scroll914-emit "COMMIT-EDITING-PASS")
         (kill-emacs 0))
     (error (scroll914-fail err)))))
