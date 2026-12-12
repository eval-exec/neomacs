;;; vertical-motion-pixel-goal-985.el --- #985 float COLS pixel goal -*- lexical-binding: t; -*-

;; Attested GNU 31.1 vs Neomacs oracle fixture for issue #985.
;;
;; `(space :align-to PX)` makes a row end at a pixel x that is not a multiple
;; of `frame-char-width'. `line-move-visual' turns that x into a FLOAT goal
;; column; GNU converts it back to pixels with `window_column_x'
;; (src/indent.c:2176-2186) and stops at the last glyph whose new pixel x does
;; not pass it (src/xdisp.c:10374-10390).
;;
;; Every goal below is derived from the row-end pixel that `posn-at-point'
;; reports, exactly as `line-move-visual' derives it, so the case is invariant
;; to the harness font and the absolute `:align-to' value.

(setq inhibit-startup-screen t
      create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)

(defun vm985-emit (line)
  "Write LINE to stderr, then append it to NEOMACS_COMMIT_RESULT_FILE."
  (princ (concat line "\n") 'external-debugging-output)
  (let ((result-file (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (unless result-file (error "NEOMACS_COMMIT_RESULT_FILE is unset"))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat line "\n") nil result-file 'append 'silent))))

(defun vm985-fail (err)
  (ignore-errors (vm985-emit (format "COMMIT-EDITING-FAIL %S" err)))
  (kill-emacs 1))

(defun vm985-row-end-pixel ()
  "Pixel x of the end of the current line, as `line-move-visual' sees it."
  (goto-char (line-end-position))
  (redisplay t)
  (sit-for 0.05)
  (car (posn-x-y (posn-at-point (point)))))

(defun vm985-vm-scan (w lnum-px label)
  "Emit `vertical-motion (cons COLS 1)' results for sub-pixel goal offsets.
W is `frame-char-width', LNUM-PX the line-number gutter in pixels (0 when
line numbers are off). COLS is `(row-end - lnum + F) / W' for each F."
  (let ((x (- (vm985-row-end-pixel) lnum-px)))
    (dolist (f '(-1.0 -0.5 0 0.25 0.5 1.5))
      (goto-char (point-min))
      (end-of-line)
      (vertical-motion (cons (/ (float (+ x f)) (float w)) 1))
      (vm985-emit (format "VM985 %s f=%s point=%d" label f (point))))))

(defun vm985-main ()
  (let* ((w (frame-char-width))
         (align-px (+ (* 10 w) 1)))
    (switch-to-buffer (get-buffer-create "*vm985*"))
    (erase-buffer)
    (insert "aa b\n" "ccccd\n")
    (let ((row1 (make-overlay 3 4))
          (row2 (make-overlay 6 10)))
      (overlay-put row1 'evaporate t)
      (overlay-put row1 'display (list 'space :align-to (list align-px)))
      (overlay-put row2 'evaporate t)
      (overlay-put row2 'display (list 'space :align-to (list align-px))))
    (fundamental-mode)
    (delete-other-windows)
    (goto-char (point-min))
    (redisplay t)
    (sit-for 0.3)
    (vm985-emit (format "VM985-INFO width=%d align=%d" w align-px))
    ;; User-visible symptom: C-n from the end of line 1.
    (goto-char (point-min))
    (end-of-line)
    (redisplay t)
    (sit-for 0.1)
    (vm985-emit (format "VM985 start point=%d col=%d" (point) (current-column)))
    (call-interactively #'next-line)
    (redisplay t)
    (sit-for 0.1)
    (vm985-emit (format "VM985 next-line point=%d" (point)))
    ;; Direct float COLS around the row-end pixel.
    (vm985-vm-scan w 0 "vm")
    ;; Reverse: C-p from the end of line 2.
    (goto-char (point-min))
    (forward-line 1)
    (end-of-line)
    (redisplay t)
    (sit-for 0.1)
    (call-interactively #'previous-line)
    (redisplay t)
    (sit-for 0.1)
    (vm985-emit (format "VM985 prev-line point=%d" (point)))
    ;; Display line numbers ON: `to_x' gains `it.lnum_pixel_width'
    ;; (src/indent.c:2463-2466), in pixels after the same `window_column_x'.
    (display-line-numbers-mode 1)
    (redisplay t)
    (sit-for 0.2)
    (setq temporary-goal-column nil)
    (goto-char (point-min))
    (end-of-line)
    (call-interactively #'next-line)
    (redisplay t)
    (sit-for 0.1)
    (vm985-emit (format "VM985 lnum-next point=%d" (point)))
    (vm985-vm-scan w (line-number-display-width t) "lnum-vm")
    (display-line-numbers-mode -1)
    ;; Hscroll > 0: GNU adds `it.first_visible_x' in pixels
    ;; (src/indent.c:2540, src/xdisp.c:3500-3501); the published row x is
    ;; already window-relative, so the goal must not count it twice.
    ;; `auto-hscroll-mode' is off so the explicit hscroll survives redisplay
    ;; on both sides (Neomacs's auto-hscroll trigger is column-based while
    ;; GNU's is pixel-based; that is a separate, pre-existing defect).
    (setq auto-hscroll-mode nil)
    (set-window-hscroll nil 2)
    (redisplay t)
    (sit-for 0.2)
    (vm985-vm-scan w 0 "hscroll-vm")
    (set-window-hscroll nil 0)
    (setq auto-hscroll-mode t)
    ;; H1: the auto-hscroll trigger decides in PIXELS (src/xdisp.c:16745
    ;; compares `w->cursor.x' against `hscroll-margin * FRAME_COLUMN_WIDTH').
    ;; Point at the stretched row's end is at window x ~11 columns, far from
    ;; the left margin, so GNU keeps the explicit hscroll. A logical-column
    ;; trigger (current-column - hscroll = 2) would reset it to 0.
    (set-window-hscroll nil 2)
    (goto-char (point-min))
    (end-of-line)
    (redisplay t)
    (sit-for 0.2)
    (vm985-emit (format "VM985 hscroll-keep hscroll=%d x=%d"
                        (window-hscroll) (car (posn-x-y (posn-at-point)))))
    (set-window-hscroll nil 0)
    (vm985-emit "COMMIT-EDITING-PASS")
    (kill-emacs 0)))

(condition-case err
    (vm985-main)
  (error (vm985-fail err)))
