;;; org-indent-convergence-927.el --- #927 org-indent convergence & row parity -*- lexical-binding: t; -*-

;; State-gated GNU Emacs 31.1 vs Neomacs GUI oracle fixture for GitHub #927.
;; Exercises a derived `org-mode' buffer with `org-startup-indented t',
;; `org-startup-folded t', `visual-line-mode' on `text-mode-hook',
;; `header-line-format', and `org-modern'-style `font-lock' `display'
;; properties.
;;
;; Under `org-indent-mode', level-1 headings receive the canonical empty string
;; `""' as their `line-prefix' text property (`lisp/org/org-indent.el:132-135,
;; 299-313'). On v0.0.21 (7b3fa9d698, prior to d18f43a58d), mode-line
;; formatting's no-op interval clear on the shared canonical empty string `""'
;; falsely bumped its collection revision, invalidating the body's
;; `CursorSourceDependencies' on every retry until `LayoutConvergenceError'
;; rejected the frame 12 times in a row.

(require 'json)
(require 'org)

(setq inhibit-startup-screen t
      org-startup-indented t
      org-startup-folded t)
(add-to-list 'default-frame-alist '(font . "DejaVu Sans Mono-11"))
(add-to-list 'default-frame-alist '(width . 80))
(add-to-list 'default-frame-alist '(height . 28))
(add-hook 'text-mode-hook #'visual-line-mode)

(define-derived-mode neo-927-org-mode org-mode "Neo927"
  (setq-local header-line-format " Neo927 Header Line")
  (font-lock-add-keywords
   nil
   '(("^\\(\\*+\\) "
      (1 (progn
           (put-text-property (match-beginning 1) (match-end 1) 'display "◉")
           'org-level-1)))
     ("^ *\\([-+]\\) "
      (1 (progn
           (put-text-property (match-beginning 1) (match-end 1) 'display "•")
           'org-list-dt))))
   'append))

(defvar neo-927-geometry nil)
(defvar neo-927-stable-polls 0)
(defvar neo-927-deadline 0)
(defvar neo-927-samples nil)

(defun neo-927-write-result (payload)
  (let ((path (getenv "NEOMACS_ORG_INDENT_927_RESULT")))
    (unless path (error "NEOMACS_ORG_INDENT_927_RESULT is unset"))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat (json-encode payload) "\n") nil path nil 'silent))))

(defun neo-927-fail (err)
  (ignore-errors
    (neo-927-write-result `((error . ,(format "%S" err))
                            (samples . ,(vconcat (nreverse neo-927-samples))))))
  (kill-emacs 1))

(defun neo-927-visual-rows (win)
  "Walk visible screen rows of WIN from `window-start' via `vertical-motion'."
  (with-selected-window win
    (save-excursion
      (goto-char (window-start win))
      (let ((rows nil)
            (limit (window-end win t))
            (guard 0))
        (while (and (< (point) limit) (< guard 60))
          (let* ((row-start (point))
                 (moved (vertical-motion 1 win))
                 (row-end (if (> moved 0) (point) (min limit (point-max))))
                 (slice (buffer-substring-no-properties
                         row-start
                         (min row-end (+ row-start 24)))))
            (push `((start . ,row-start)
                    (text . ,slice))
                  rows)
            (when (= moved 0)
              (setq guard 60)))
          (setq guard (1+ guard)))
        (vconcat (nreverse rows))))))

(defun neo-927-record-sample (phase)
  (let* ((w (selected-window))
         (p (posn-at-point nil w))
         (col-row (and p (posn-col-row p)))
         (ci (window-cursor-info w))
         (hdr (window-line-height 'header-line w))
         (body-pos (save-excursion
                     (goto-char (point-min))
                     (forward-line 2)
                     (point)))
         (lp1 (get-text-property (point-min) 'line-prefix))
         (wp1 (get-text-property (point-min) 'wrap-prefix))
         (lpb (get-text-property body-pos 'line-prefix))
         (wpb (get-text-property body-pos 'wrap-prefix)))
    (push `((phase . ,phase)
            (org_indent_mode . ,(if (bound-and-true-p org-indent-mode) t :json-false))
            (visual_line_mode . ,(if (bound-and-true-p visual-line-mode) t :json-false))
            (header_line_present . ,(if (consp hdr) t :json-false))
            (line_prefix_at_1 . ,(and (stringp lp1) (substring-no-properties lp1)))
            (wrap_prefix_at_1 . ,(and (stringp wp1) (substring-no-properties wp1)))
            (line_prefix_at_body . ,(and (stringp lpb) (substring-no-properties lpb)))
            (wrap_prefix_at_body . ,(and (stringp wpb) (substring-no-properties wpb)))
            (window_start . ,(window-start w))
            (point . ,(point))
            (posn_col . ,(and col-row (car col-row)))
            (posn_row . ,(and col-row (cdr col-row)))
            (cursor_present . ,(if (vectorp ci) t :json-false))
            (rows . ,(neo-927-visual-rows w)))
          neo-927-samples)))

(defun neo-927-await-readback ()
  (condition-case err
      (let* ((png (getenv "NEOMACS_DEBUG_SURFACE_READBACK_PNG"))
             (written (and png
                           (file-regular-p png)
                           (> (file-attribute-size (file-attributes png)) 0))))
        (cond
         ((or (null png) written) (kill-emacs 0))
         ((> (float-time) neo-927-deadline)
          (neo-927-fail (list 'readback-timeout png)))
         (t (run-at-time 0.02 nil #'neo-927-await-readback))))
    (error (neo-927-fail err))))

(defun neo-927-measure-after-indent (buf)
  (condition-case err
      (progn
        (switch-to-buffer buf)
        (let* ((lp1 (get-text-property (point-min) 'line-prefix))
               (body-pos (save-excursion
                           (goto-char (point-min))
                           (forward-line 2)
                           (point)))
               (wpb (get-text-property body-pos 'wrap-prefix))
               (ready (and (null org-indent-agentized-buffers)
                           (equal lp1 "")
                           (stringp wpb)
                           (> (length wpb) 0))))
          (cond
           (ready
            ;; Phase 1: folded startup with org-indent properties settled.
            (redisplay t)
            (neo-927-record-sample "folded")
            ;; Phase 2: unfold all headings and redisplay long wrapped lines.
            (org-fold-show-all)
            (goto-char (point-min))
            (set-window-start (selected-window) (point-min))
            (redisplay t)
            (neo-927-record-sample "unfolded")
            ;; Phase 3: move point onto a wrapped visual continuation row.
            (goto-char (point-min))
            (forward-line 2)
            (vertical-motion 1)
            (redisplay t)
            (neo-927-record-sample "wrapped_point")
            (neo-927-write-result
             `((error . nil)
               (samples . ,(vconcat (reverse neo-927-samples)))))
            (if (getenv "NEOMACS_ORG_INDENT_927_AWAIT_READBACK")
                (progn
                  (setq neo-927-deadline (+ (float-time) 10))
                  (run-at-time 0.02 nil #'neo-927-await-readback))
              (kill-emacs 0)))
           ((> (float-time) neo-927-deadline)
            (neo-927-fail (list 'org-indent-timeout lp1 wpb org-indent-agentized-buffers)))
           (t
            (redisplay t)
            (run-at-time 0.35 nil #'neo-927-measure-after-indent buf)))))
    (error (neo-927-fail err))))

(defun neo-927-start ()
  (condition-case err
      (let ((buf (get-buffer-create "*Neo927*")))
        (delete-other-windows)
        (switch-to-buffer buf)
        (erase-buffer)
        (dotimes (i 12)
          (insert (format "* Heading %d :tag1:tag2:\n" (1+ i)))
          (insert (format "** Subheading %d\n" (1+ i)))
          (insert (concat "Paragraph line that wraps cleanly across visual rows under visual-line-mode with org-indent-mode active: "
                          (mapconcat (lambda (k) (format "word%02d" k)) (number-sequence 1 24) " ")
                          "\n"))
          (insert "   - bullet item with *bold* and =code=\n\n"))
        (goto-char (point-min))
        (neo-927-org-mode)
        (redisplay t)
        (setq neo-927-deadline (+ (float-time) 15))
        (run-at-time 0.35 nil #'neo-927-measure-after-indent buf))
    (error (neo-927-fail err))))

(defun neo-927-settle-frame ()
  (condition-case err
      (let ((geometry (list (frame-pixel-width)
                            (frame-pixel-height)
                            (window-inside-pixel-edges))))
        (redisplay t)
        (if (equal geometry neo-927-geometry)
            (setq neo-927-stable-polls (1+ neo-927-stable-polls))
          (setq neo-927-geometry geometry
                neo-927-stable-polls 0))
        (cond
         ((>= neo-927-stable-polls 5) (neo-927-start))
         ((> (float-time) neo-927-deadline)
          (neo-927-fail (list 'frame-settle-timeout geometry)))
         (t (run-at-time 0.02 nil #'neo-927-settle-frame))))
    (error (neo-927-fail err))))

(add-hook 'window-setup-hook
          (lambda ()
            (setq neo-927-deadline (+ (float-time) 15))
            (run-at-time 0.02 nil #'neo-927-settle-frame)))
