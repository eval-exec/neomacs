;;; scroll-preserve-x-914-oracle.el --- #914/#20934 GUI scroll-preserve-screen-position parity -*- lexical-binding: t; -*-

;; Attested GNU 31.1 vs Neomacs X11 oracle fixture for #914 / #20934:
;; Verifies identical `(window-start)`, `(point)`, `(posn-point)`, and
;; `(posn-actual-col-row)` under `scroll-preserve-screen-position t` across:
;; 1. Long single physical wrapped line (> 45 visual rows, beyond 32-row cap)
;; 2. Multi-row continuation paragraphs (`truncate-lines nil`)
;; 3. Wide CJK characters mixed with ASCII
;; 4. Tab-separated columns (`tab-width 8`)
;; 5. Overlay `before-string` with newline + zero-goal-x invisible prefix +
;;    small-face / `line-height t` / tall `(space :width 4)` prefix rows

(setq inhibit-startup-screen t
      create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)

(defun sp914-emit (line)
  "Write LINE to stderr, then append it to NEOMACS_COMMIT_RESULT_FILE."
  (princ (concat line "\n") 'external-debugging-output)
  (let ((result-file (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (unless result-file (error "NEOMACS_COMMIT_RESULT_FILE is unset"))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat line "\n") nil result-file 'append 'silent))))

(defun sp914-fail (err)
  (ignore-errors (sp914-emit (format "COMMIT-EDITING-FAIL %S" err)))
  (kill-emacs 1))

(defun sp914-snapshot-state ()
  (let* ((ws (window-start))
         (pt (point))
         (p (posn-at-point)))
    (list ws pt (current-column) (posn-point p) (cdr (posn-actual-col-row p)))))

(defun sp914-run-steps (name steps-seq)
  (setq last-command nil)
  (let ((checkpoints (list (sp914-snapshot-state))))
    (dolist (phase steps-seq)
      (let ((dir (car phase))
            (arg (cadr phase))
            (mode (caddr phase)))
        (condition-case nil
            (if (eq dir 'up)
                (progn (scroll-up arg) (setq last-command 'scroll-up-command))
              (progn (scroll-down arg) (setq last-command 'scroll-down-command)))
          (end-of-buffer nil)
          (beginning-of-buffer nil))
        (when (eq mode 'redisplay)
          (redisplay))
        (when (eq mode 'checkpoint)
          (redisplay)
          (push (sp914-snapshot-state) checkpoints))))
    (sp914-emit (format "PRESERVE-914 %s %S" name (nreverse checkpoints)))))

;; Case 1: Single physical line spanning > 60 wrapped visual rows (> 32-row cap).
(defun sp914-case-long-wrapped ()
  (let ((buf (get-buffer-create "*sp914-long-wrapped*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (setq-local truncate-lines nil)
    (setq-local word-wrap nil)
    (setq scroll-preserve-screen-position t)
    (dotimes (i 900)
      (insert (format "word%03d__" i)))
    (insert "\n")
    (goto-char (point-min))
    (set-window-start (selected-window) (point-min))
    (redisplay t)
    ;; Advance past row 35 (beyond the 32-row cap), then put point mid-row.
    (scroll-up nil)
    (scroll-up nil)
    (redisplay t)
    (goto-char (window-start))
    (vertical-motion '(24 . 5))
    (redisplay t)
    (sp914-run-steps
     "long-wrapped-gt32"
     '((up nil checkpoint)
       (up nil burst)
       (up nil checkpoint)
       (down nil checkpoint)
       (down nil burst)
       (down nil checkpoint)))))

;; Case 2: Multi-row continuation paragraphs (`truncate-lines nil`).
(defun sp914-case-continuation ()
  (let ((buf (get-buffer-create "*sp914-continuation*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (setq-local truncate-lines nil)
    (setq-local word-wrap nil)
    (setq scroll-preserve-screen-position t)
    (dotimes (i 80)
      (insert (format "para-%02d: " i))
      (dotimes (j 22)
        (insert (format "seg%02d_%02d " i j)))
      (insert "\n"))
    (goto-char (point-min))
    (set-window-start (selected-window) (point-min))
    (redisplay t)
    ;; Land on a continuation row (row 1 of para-02) at visual column 30.
    (forward-line 2)
    (vertical-motion '(30 . 1))
    (redisplay t)
    (sp914-run-steps
     "continuation-rows"
     '((up nil checkpoint)
       (up nil burst)
       (up nil checkpoint)
       (down nil checkpoint)
       (down nil burst)
       (down nil checkpoint)))))

;; Case 3: Mixed ASCII + wide CJK characters (varying CJK/ASCII prefixes).
(defun sp914-case-wide-cjk ()
  (let ((buf (get-buffer-create "*sp914-wide-cjk*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (setq-local truncate-lines t)
    (setq scroll-preserve-screen-position t)
    (dotimes (i 160)
      (insert (format "L%03d 日本語テストABC漢字幅確認0123456789世界平和XYZ%03d\n" i i)))
    (goto-char (point-min))
    (set-window-start (selected-window) (point-min))
    (redisplay t)
    (forward-line 6)
    (move-to-column 22)
    (redisplay t)
    (sp914-run-steps
     "wide-cjk"
     '((up 20 checkpoint)
       (up 20 burst)
       (up 20 checkpoint)
       (down 20 checkpoint)
       (down 20 burst)
       (down 20 checkpoint)))))

;; Case 4: Tabs (`tab-width 8`) with point positioned after multiple tabs.
(defun sp914-case-tabs ()
  (let ((buf (get-buffer-create "*sp914-tabs*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (setq-local truncate-lines t)
    (setq-local tab-width 8)
    (setq scroll-preserve-screen-position t)
    (dotimes (i 160)
      (insert (format "\tL%03d\tcolA\t\tcolB_%02d\tvalue_%03d_tail\n" i (mod i 17) i)))
    (goto-char (point-min))
    (set-window-start (selected-window) (point-min))
    (redisplay t)
    (forward-line 8)
    (move-to-column 28)
    (redisplay t)
    (sp914-run-steps
     "tabs"
     '((up nil checkpoint)
       (up nil burst)
       (up nil checkpoint)
       (down nil checkpoint)
       (down nil burst)
       (down nil checkpoint)))))

;; Case 5: Overlay before-string newline + invisible prefix at x=0 + mixed heights.
(defun sp914-case-edge-rows ()
  (let ((buf (get-buffer-create "*sp914-edge-rows*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (setq-local truncate-lines t)
    (setq-local buffer-invisibility-spec t)
    (setq scroll-preserve-screen-position t)
    (dotimes (i 120)
      (let ((p (point)))
        (cond
         ((= (mod i 11) 3)
          (insert (propertize (format "small-%03d-abcdefghijklmnopqrstuvwxyz\n" i)
                              'face '(:height 0.7))))
         ((= (mod i 11) 5)
          (insert (propertize (format "lht-%03d-abcdefghijklmnopqrstuvwxyz\n" i)
                              'face '(:height 0.7) 'line-height t)))
         ((= (mod i 11) 7)
          (insert (propertize (format "pref-%03d-abcdefghijklmnopqrstuvwxyz\n" i)
                              'line-prefix
                              (propertize " " 'display '(space :width 4) 'face '(:height 1.8)))))
         (t
          (insert (format "line-%03d-abcdefghijklmnopqrstuvwxyz\n" i))))
        (when (= i 38)
          (let ((ov (make-overlay p (+ p 4))))
            (overlay-put ov 'before-string "OVERLAY-HDR\n")))
        (when (= i 48)
          (put-text-property p (+ p 5) 'invisible t))))
    (goto-char (point-min))
    (set-window-start (selected-window) (point-min))
    (redisplay t)
    (forward-line 8)
    (move-to-column 14)
    (redisplay t)
    (sp914-run-steps
     "edge-rows-mixed-heights"
     '((up 30 checkpoint)
       (up 10 checkpoint)
       (down 20 checkpoint)
       (down 20 checkpoint)))))

(set-frame-size (selected-frame) 80 28)
(delete-other-windows)
(redisplay t)

(run-at-time
 0.3 nil
 (lambda ()
   (condition-case err
       (progn
         (sp914-case-long-wrapped)
         (sp914-case-continuation)
         (sp914-case-wide-cjk)
         (sp914-case-tabs)
         (sp914-case-edge-rows)
         (sp914-emit "COMMIT-EDITING-PASS")
         (kill-emacs 0))
     (error (sp914-fail err)))))
