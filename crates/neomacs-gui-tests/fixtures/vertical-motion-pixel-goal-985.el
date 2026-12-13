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

(defun vm985-fresh (name)
  "A fresh truncated fundamental buffer, point at BOL, hscroll 0."
  (switch-to-buffer (get-buffer-create name))
  (erase-buffer)
  (fundamental-mode)
  (setq truncate-lines t)
  (setq-local display-line-numbers nil)
  (set-window-hscroll nil 0)
  (goto-char (point-min)))

(defun vm985-settle ()
  (redisplay t)
  (sit-for 0.15)
  (redisplay t))

(defun vm985-ce-scan ()
  "F1: C-e auto-hscroll forms (GUI). GNU hscroll_window_tree is
pixel-based; the C-e target is `text_area_width - 4 * colw' and the amount
is the infinite-width walk of the line (xdisp.c:16745-16862)."
  (dolist (cfg '((ce-nl t nil 0 5 t)
                 (ce-eob nil nil 0 5 t)
                 (ce-lnum t t 0 5 t)
                 (ce-step10 t nil 10 5 t)
                 (ce-frac t nil 0.25 5 t)
                 (ce-current-line t nil 0 5 current-line)))
    (let ((label (nth 0 cfg))
          (nl (nth 1 cfg))
          (lnums (nth 2 cfg))
          (step (nth 3 cfg))
          (margin (nth 4 cfg))
          (mode (nth 5 cfg)))
      (vm985-fresh "*vm985-ce*")
      (when lnums (setq-local display-line-numbers t))
      (insert (make-string 300 ?x))
      (when nl (insert "\n"))
      (goto-char (point-min))
      (vm985-settle)
      (let ((hscroll-step step)
            (hscroll-margin margin))
        (setq-local auto-hscroll-mode mode)
        (call-interactively #'end-of-line)
        (vm985-settle))
      ;; `current-line' hscroll leaves GNU's `posn-at-point' without a posn
      ;; on this row (it answers nil while `window-hscroll' is already
      ;; correct), so that case asserts the AMOUNT only. The other cases
      ;; assert both the amount and the produced cursor x.
      (if (eq mode 'current-line)
          (vm985-emit (format "VM985 %s hscroll=%S"
                              label (window-hscroll)))
        (vm985-emit (format "VM985 %s hscroll=%S x=%S"
                            label (window-hscroll)
                            (car (posn-x-y (posn-at-point)))))))))

(defun vm985-lnum-scaled ()
  "F2: the line-number field's REAL pixel width, not cols * colw.
GNU adds `it.lnum_pixel_width' to `to_x' (indent.c:2463) and
`line-number-display-width' reports the same realized width."
  (vm985-fresh "*vm985-lnum2*")
  (setq-local display-line-numbers t)
  (face-remap-add-relative 'line-number :height 2.0)
  (insert "abcdefghijklmnop\nqrstuvwxyzABCDEF\n")
  (goto-char 5)
  (vm985-settle)
  (vm985-emit (format "VM985 lnum2 lndw-t=%S lndw-cols=%S posn-x=%S"
                      (line-number-display-width t)
                      (line-number-display-width 'columns)
                      (car (posn-x-y (posn-at-point 1)))))
  (dolist (c '(0 2 4 4.5 6))
    (goto-char 5)
    (vertical-motion (cons c 1))
    (vm985-emit (format "VM985 lnum2-vm cols=%s point=%d" c (point)))))

(defun vm985-curcol ()
  "F6: CUR-COL is the walk's START x (indent.c:2300-2304, 2468-2473).
With LINES = 0 a start at or before the goal walks FORWARD from point."
  (vm985-fresh "*vm985-curcol*")
  (setq truncate-lines nil)
  (insert "abcdefghijklmnop\nqrstuvwxyz\n")
  (vm985-settle)
  (dolist (c '((7 3 0) (7 3 6) (7 3 nil) (7 10 2) (7 2 5)))
    (goto-char (nth 0 c))
    (vertical-motion (cons (nth 1 c) 0) nil (nth 2 c))
    (vm985-emit (format "VM985 curcol pt=%s cols=%s curcol=%S point=%d"
                        (nth 0 c) (nth 1 c) (nth 2 c) (point)))))

(defun vm985-nodisp ()
  "F5: a buffer displayed in no window still walks through the selected
window's display iterator (indent.c:2337-2346), so `(space :align-to PX)'
and float COLS resolve in PIXELS."
  (let ((w (frame-char-width)))
    (with-temp-buffer
      (insert "aa b\nccccd\n")
      (put-text-property 3 4 'display (list 'space :align-to (list 200)))
      (put-text-property 6 10 'display (list 'space :align-to (list 200)))
      (dolist (c (list (- (/ 200.0 w) 0.6) (- (/ 200.0 w) 0.1)
                       (/ 200.0 w) (+ (/ 200.0 w) 0.5)
                       (/ (+ 200.0 w) w) (+ (/ 200.0 w) 1.6)))
        (goto-char 5)
        (vertical-motion (cons c 1))
        (vm985-emit (format "VM985 nodisp cols=%.4f point=%d" c (point)))))))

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
    (vm985-ce-scan)
    (vm985-lnum-scaled)
    (vm985-curcol)
    (vm985-nodisp)
    (vm985-emit "COMMIT-EDITING-PASS")
    (kill-emacs 0)))

(condition-case err
    (vm985-main)
  (error (vm985-fail err)))
