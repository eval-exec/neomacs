;;; motion-display-when-point-dependency.el --- GNU oracle for point-dependent display (when ...) in vertical-motion and line-pixel-height -*- lexical-binding: t; -*-

;; Verifies GNU Emacs 31.1 semantics when point moves without redisplay in a
;; buffer containing point-dependent `(when FORM . SPEC)' display properties:
;;   - `vertical-motion' builds a fresh iterator from current PT
;;     (`src/indent.c:2315-2319`) and re-evaluates `when' (`src/xdisp.c:6134`).
;;   - `line-pixel-height' likewise reflects the new `when' result for current PT.

(let ((out-file (or (getenv "NEOMACS_MOTION_DISPLAY_WHEN_ORACLE_RESULT")
                    (error "NEOMACS_MOTION_DISPLAY_WHEN_ORACLE_RESULT not set")))
      (rows nil))
  ;; M1: vertical-motion with text-property display (when (< (point) 20) ...).
  (let ((buf (get-buffer-create "*motion-when-m1*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (dotimes (_ 20) (insert "line\n"))
    (put-text-property 31 32 'display '(when (< (point) 20) . "A\nB\nC\n"))
    (goto-char 1)
    (set-window-start nil 1 t)
    (redisplay t)
    (goto-char 61)
    (let* ((moved (vertical-motion -10))
           (pt (point)))
      (push (format "M1 moved=%S pt=%S" moved pt) rows)))

  ;; M2: line-pixel-height on the same line when display (when (< (point) 10) ...)
  ;; toggles a tall face replacement without an intervening redisplay.
  (let ((buf (get-buffer-create "*motion-when-m2*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (dotimes (_ 10) (insert "line0123456789\n"))
    (put-text-property
     1 5 'display
     `(when (< (point) 10) . ,(propertize "TALL" 'face '(:height 2.5))))
    (goto-char 1)
    (set-window-start nil 1 t)
    (redisplay t)
    (let ((h-tall (line-pixel-height)))
      (goto-char 12)
      (let ((h-after-move (line-pixel-height)))
        (goto-char 20)
        (let ((h-plain (line-pixel-height)))
          (push (format "M2 tall_gt_after=%S after_eq_plain=%S"
                        (> h-tall h-after-move)
                        (= h-after-move h-plain))
                rows)))))

  ;; M3: vertical-motion with overlay display (when (< (point) 20) ...).
  (let ((buf (get-buffer-create "*motion-when-m3*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (dotimes (_ 20) (insert "line\n"))
    (let ((ov (make-overlay 31 32)))
      (overlay-put ov 'display '(when (< (point) 20) . "A\nB\nC\n")))
    (goto-char 1)
    (set-window-start nil 1 t)
    (redisplay t)
    (goto-char 61)
    (let* ((moved (vertical-motion -10))
           (pt (point)))
      (push (format "M3 moved=%S pt=%S" moved pt) rows)))

  ;; M4: pos-visible-in-window-p and posn-at-point with text-property
  ;; display (when (< (point) 20) ...) after bare goto-char without redisplay.
  (let ((buf (get-buffer-create "*motion-when-m4*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (dotimes (_ 20) (insert "line\n"))
    (put-text-property 31 32 'display '(when (< (point) 20) . "A\nB\nC\n"))
    (goto-char 1)
    (set-window-start nil 1 t)
    (redisplay t)
    (let ((y1 (nth 1 (pos-visible-in-window-p 40 nil t)))
          (r1 (cdr (posn-col-row (posn-at-point 40)))))
      (goto-char 61)
      (let ((y2 (nth 1 (pos-visible-in-window-p 40 nil t)))
            (r2 (cdr (posn-col-row (posn-at-point 40)))))
        (push (format "M4 r1=%S r2=%S y2_lt_y1=%S" r1 r2 (< y2 y1)) rows))))

  ;; M5: overlay before-string containing display (when (< (point) 20) ...).
  (let ((buf (get-buffer-create "*motion-when-m5*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (dotimes (_ 20) (insert "line\n"))
    (let ((ov (make-overlay 31 31)))
      (overlay-put ov 'before-string
                   (propertize "X" 'display '(when (< (point) 20) . "A\nB\nC\n"))))
    (goto-char 1)
    (set-window-start nil 1 t)
    (redisplay t)
    (let ((r1 (cdr (posn-col-row (posn-at-point 40)))))
      (goto-char 61)
      (let* ((r2 (cdr (posn-col-row (posn-at-point 40))))
             (moved (vertical-motion -10))
             (pt (point)))
        (push (format "M5 r1=%S r2=%S moved=%S pt=%S" r1 r2 moved pt) rows))))

  ;; M6: buffer-local line-prefix variable containing display (when ...).
  (let ((buf (get-buffer-create "*motion-when-m6*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (dotimes (_ 20) (insert "line\n"))
    (setq-local line-prefix
                (propertize "P" 'display '(when (< (point) 20) . "XXXXXXXXXX")))
    (goto-char 1)
    (set-window-start nil 1 t)
    (redisplay t)
    (let ((x1 (car (pos-visible-in-window-p 31 nil t))))
      (goto-char 61)
      (let ((x2 (car (pos-visible-in-window-p 31 nil t))))
        (push (format "M6 x2_lt_x1=%S" (< x2 x1)) rows))))

  ;; M7: char-property-alias-alist aliasing display to a custom property.
  (let ((buf (get-buffer-create "*motion-when-m7*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (dotimes (_ 20) (insert "line\n"))
    (setq-local char-property-alias-alist '((display my-disp)))
    (put-text-property 31 32 'my-disp '(when (< (point) 20) . "A\nB\nC\n"))
    (goto-char 1)
    (set-window-start nil 1 t)
    (redisplay t)
    (goto-char 61)
    (let* ((moved (vertical-motion -10))
           (pt (point)))
      (push (format "M7 moved=%S pt=%S" moved pt) rows)))

  ;; M8: window-text-pixel-size with FROM inside a leading invisible prefix.
  (let ((buf (get-buffer-create "*motion-when-m8*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (insert "first\n")
    (let ((inv-start (point)))
      (insert "hidden-prefix")
      (let ((vis-start (point)))
        (insert "VISIBLE\n")
        (setq buffer-invisibility-spec t)
        (put-text-property inv-start vis-start 'invisible t)
        (goto-char 1)
        (set-window-start nil 1 t)
        (redisplay t)
        (let ((sz-full (window-text-pixel-size nil vis-start (point-max)))
              (sz-inv-mid (window-text-pixel-size nil (+ inv-start 3) (point-max)))
              (sz-inv-start (window-text-pixel-size nil inv-start (point-max)))
              (sz-lim-full (window-text-pixel-size nil vis-start (point-max) 200))
              (sz-lim-mid (window-text-pixel-size nil (+ inv-start 3) (point-max) 200)))
          (push (format "M8 eq_mid=%S eq_start=%S eq_lim_mid=%S"
                        (equal sz-full sz-inv-mid)
                        (equal sz-full sz-inv-start)
                        (equal sz-lim-full sz-lim-mid))
                rows)))))

  (with-temp-file out-file
    (dolist (row (nreverse rows))
      (insert row "\n")))
  (kill-emacs 0))
