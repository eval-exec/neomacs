;;; mouse-absolute-divider-drag-gui-oracle.el --- GNU/Neomacs GUI oracle -*- lexical-binding: t; -*-
;;
;; Issue #971: `mouse-absolute-pixel-position' answered (0 . 0) on every
;; Neomacs GUI frame, so `mouse-drag-line' (lisp/mouse.el:862-871, 908, 974)
;; measured zero growth and dragging a window divider did nothing.
;;
;; GNU 31.1 contract: the toolkit arm of `mouse-absolute-pixel-position'
;; (lisp/frame.el:2375-2397) reads the host pointer in display coordinates:
;; `x_query_pointer' on the root window (src/xfns.c:7205-7228), `GetCursorPos'
;; (src/w32fns.c:9697-9712).  `set-mouse-pixel-position' places the pointer
;; relative to the frame's native area, whose display origin is the
;; `native-edges' left/top of `frame-edges'.
;;
;; Protocol:
;; 1. After the frame is up, record the warp row in the result file.
;; 2. Write NEOMACS_MOUSE_ABS_READY as "(X . Y)", the frame-native pixel
;;    position of the middle of the right divider of the left window.
;; 3. The host drags from there 80 pixels to the right with real pointer
;;    input; the post-command hook of `mouse-drag-vertical-line' records the
;;    left window's pixel-width growth and the frame's column width.

(menu-bar-mode -1)
(tool-bar-mode -1)
(when (fboundp 'scroll-bar-mode)
  (scroll-bar-mode -1))
(setq window-divider-default-right-width 8
      window-divider-default-places 'right-only)
(window-divider-mode 1)
(setq mouse-autoselect-window nil)

(defvar mouse-abs-oracle-result (getenv "NEOMACS_MOUSE_ABS_RESULT"))
(defvar mouse-abs-oracle-ready (getenv "NEOMACS_MOUSE_ABS_READY"))
(defvar mouse-abs-oracle-rows nil)
(defvar mouse-abs-oracle-left nil)
(defvar mouse-abs-oracle-left-width nil)

(defun mouse-abs-oracle-finish (code)
  (with-temp-file mouse-abs-oracle-result
    (let ((print-length nil) (print-level nil))
      (dolist (row (reverse mouse-abs-oracle-rows))
        (prin1 row (current-buffer))
        (insert "\n"))))
  (kill-emacs code))

(defun mouse-abs-oracle-warp-row ()
  "Pointer placed through the frame lands at native origin + offset."
  (let ((frame (selected-frame)))
    (set-mouse-pixel-position frame 40 50)
    (let ((abs (mouse-absolute-pixel-position))
          (native (frame-edges frame 'native-edges)))
      (list :warp-relative
            (cons (- (car abs) (nth 0 native))
                  (- (cdr abs) (nth 1 native)))))))

(defvar mouse-abs-oracle-drag-command nil)

(defun mouse-abs-oracle-record-drag ()
  "Record divider growth after `mouse-drag-line' has seen the motion.
`mouse-drag-vertical-line' returns as soon as it installs the transient
map (lisp/mouse.el:1037-1069).  The width change arrives with later
`mouse-movement' events, so the sample has to wait for the host drag."
  (when mouse-abs-oracle-left
    (push (list :drag-command (or mouse-abs-oracle-drag-command 'none)
                :growth-px (- (window-pixel-width mouse-abs-oracle-left)
                               mouse-abs-oracle-left-width)
                :column-px (frame-char-width))
          mouse-abs-oracle-rows))
  (mouse-abs-oracle-finish 0))

(add-hook 'post-command-hook
          (lambda ()
            (when (and (eq this-command 'mouse-drag-vertical-line)
                       mouse-abs-oracle-left
                       (null mouse-abs-oracle-drag-command))
              (setq mouse-abs-oracle-drag-command this-command)
              ;; The host's xdotool drag is about one second of steps
              ;; after the click.  Two seconds leaves that motion inside
              ;; the transient map before the width is read.
              (run-with-timer 2.0 nil #'mouse-abs-oracle-record-drag))))

(run-with-timer
 1.0 nil
 (lambda ()
   (delete-other-windows)
   (let* ((left (selected-window))
          (right (split-window-right)))
     (ignore right)
     (setq mouse-abs-oracle-left left
           mouse-abs-oracle-left-width (window-pixel-width left))
     (push (mouse-abs-oracle-warp-row) mouse-abs-oracle-rows)
     (redisplay t)
     (let* ((edges (window-pixel-edges left))
            (divider-x (- (nth 2 edges) (/ (window-right-divider-width left) 2)))
            (divider-y (/ (+ (nth 1 edges) (nth 3 edges)) 2)))
       (with-temp-file mouse-abs-oracle-ready
         (prin1 (cons divider-x divider-y) (current-buffer)))))))

;; Watchdog: without a drag there is nothing to compare, so fail loudly.
(run-with-timer 30 nil (lambda () (mouse-abs-oracle-finish 2)))
