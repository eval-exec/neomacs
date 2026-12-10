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
;; 1. Move the selected frame with `set-frame-position' to (120, 90).
;; 2. Write NEOMACS_MOUSE_ABS_READY as "(X . Y)", the frame-native pixel
;;    position of the middle of the right divider of the left window.
;; 3. The host warps the pointer to the screen point (401, 301) and creates
;;    NEOMACS_MOUSE_ABS_SCREEN_WARP.  The fixture then records
;;    `mouse-absolute-pixel-position' itself, not that value minus
;;    `frame-edges'.
;; 4. The host drags from the divider 80 pixels to the right; the
;;    post-command hook of `mouse-drag-vertical-line' records growth.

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
(defvar mouse-abs-oracle-screen-warp (getenv "NEOMACS_MOUSE_ABS_SCREEN_WARP"))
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

(defun mouse-abs-oracle-record-screen-point ()
  "Record the host pointer after the screen warp file appears.
The host moves the pointer to a known screen point, then creates
`mouse-abs-oracle-screen-warp'.  The row is the raw cons from
`mouse-absolute-pixel-position', the same value GNU reads from the
display root."
  (if (and mouse-abs-oracle-screen-warp
           (file-exists-p mouse-abs-oracle-screen-warp))
      (push (list :abs (mouse-absolute-pixel-position))
            mouse-abs-oracle-rows)
    (run-with-timer 0.05 nil #'mouse-abs-oracle-record-screen-point)))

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
   (set-frame-position (selected-frame) 120 90)
   (delete-other-windows)
   (let* ((left (selected-window))
          (right (split-window-right)))
     (ignore right)
     (setq mouse-abs-oracle-left left
           mouse-abs-oracle-left-width (window-pixel-width left))
     (redisplay t)
     (let* ((edges (window-pixel-edges left))
            (native (frame-edges (selected-frame) 'native-edges))
            (divider-x (+ (nth 0 native)
                          (- (nth 2 edges)
                             (/ (window-right-divider-width left) 2))))
            (divider-y (+ (nth 1 native)
                          (/ (+ (nth 1 edges) (nth 3 edges)) 2))))
       ;; Screen pixels. `window-pixel-edges' is frame-relative, and the
       ;; frame is no longer at the display origin.
       (with-temp-file mouse-abs-oracle-ready
         (prin1 (cons divider-x divider-y) (current-buffer)))
       (mouse-abs-oracle-record-screen-point)))))

;; Watchdog: without a drag there is nothing to compare, so fail loudly.
(run-with-timer 30 nil (lambda () (mouse-abs-oracle-finish 2)))
