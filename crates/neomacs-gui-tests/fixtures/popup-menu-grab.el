;;; popup-menu-grab.el --- #986: an X11 popup menu holds the pointer -*- lexical-binding: t; -*-
;;
;; Runs unchanged on GNU Emacs and Neomacs. The window shows a buffer with a
;; 3-column left margin, a tab line and a header line, and binds the keymap
;; `pm-map' to [down-mouse-3], the shape of a right-click context menu. The
;; host injects X11 input and reads:
;;   NEOMACS_GRAB_OUT    the log written by `pm-log' (append only)
;;   NEOMACS_GRAB_READY  created once the buffer is displayed
;;   NEOMACS_GRAB_STOP   the fixture exits when this file appears

(menu-bar-mode -1)
(tool-bar-mode -1)
(when (fboundp 'scroll-bar-mode) (scroll-bar-mode -1))
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))

(defvar pm-out (getenv "NEOMACS_GRAB_OUT"))

(defun pm-log (fmt &rest args)
  (with-temp-buffer
    (insert (apply #'format fmt args) "\n")
    (append-to-file (point-min) (point-max) pm-out)))

(defun pm-setup ()
  (delete-other-windows)
  (switch-to-buffer (get-buffer-create "pm"))
  (erase-buffer)
  (dotimes (i 30) (insert (format "line %d of the popup menu grab probe\n" i)))
  (goto-char (point-min))
  (setq-local left-margin-width 3)
  (setq-local header-line-format " Header ")
  (setq-local tab-line-format " TabLine ")
  (set-window-buffer (selected-window) (current-buffer)))

;; A click in the margin, the fringe or the text records the click's own posn
;; and what `posn-at-x-y' answers for the same frame pixel.
(defun pm-record (event)
  (interactive "e")
  (let* ((s (event-start event)))
    (pm-log "EVENT area=%S xy=%S" (posn-area s) (posn-x-y s))
    (let* ((mp (mouse-pixel-position))
           (p (posn-at-x-y (cadr mp) (cddr mp) (car mp))))
      (pm-log "MOUSE posn-at-x-y area=%S xy=%S" (posn-area p) (posn-x-y p)))))
(global-set-key [left-margin mouse-1] #'pm-record)
(global-set-key [left-fringe mouse-1] #'pm-record)
(global-set-key [mouse-1] #'pm-record)
(global-set-key [left-margin down-mouse-1] #'ignore)
(global-set-key [left-fringe down-mouse-1] #'ignore)
(global-set-key [down-mouse-1] #'ignore)

(defvar pm-sub (make-sparse-keymap "Sub"))
(define-key pm-sub [x] '(menu-item "Sub Item X" (lambda () (interactive) (pm-log "SELECTED X"))))
(defvar pm-map (make-sparse-keymap "PM"))
(define-key pm-map [a] '(menu-item "PM Item A" (lambda () (interactive) (pm-log "SELECTED A"))))
(define-key pm-map [b] '(menu-item "PM Item B" (lambda () (interactive) (pm-log "SELECTED B"))))
(define-key pm-map [c] (list 'menu-item "PM Submenu" pm-sub))
(global-set-key [left-margin down-mouse-3] pm-map)
(global-set-key [left-fringe down-mouse-3] pm-map)
(global-set-key [down-mouse-3] pm-map)
(global-set-key [left-margin mouse-3] #'ignore)
(global-set-key [left-fringe mouse-3] #'ignore)
(global-set-key [mouse-3] #'ignore)

(defun pm-ready ()
  (pm-setup)
  (redisplay t)
  (let ((w (selected-window)))
    (pm-log "EDGES pixel=%S inside=%S fringes=%S margins=%S tab=%S header=%S"
            (window-pixel-edges w) (window-inside-pixel-edges w)
            (window-fringes w) (window-margins w)
            (window-tab-line-height w) (window-header-line-height w))))

(defun pm-stop ()
  (when (file-exists-p (getenv "NEOMACS_GRAB_STOP")) (kill-emacs 0)))
(run-at-time 0.2 0.1 #'pm-stop)
;; Without host input, exit through the same path instead of hanging the run.
(run-with-timer 90 nil #'pm-stop)
(with-temp-file (getenv "NEOMACS_GRAB_READY") (insert "ready"))
(run-with-timer 1.0 nil #'pm-ready)
