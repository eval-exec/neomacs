;;; mouse-face-redraw.el --- Redraws under a resting pointer -*- lexical-binding: t; -*-

;; The pointer rests on `mouse-face' text while a timer changes another line.
;; The state file holds the number of finished redraws.
(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)
(set-face-attribute 'highlight nil :background "#ff0000")

(defvar mouse-face-redraw-count 0)

(defun mouse-face-redraw-step ()
  (with-current-buffer "*mouse-face-redraw*"
    (save-excursion
      (goto-char (point-max))
      (delete-region (line-beginning-position) (point))
      (setq mouse-face-redraw-count (1+ mouse-face-redraw-count))
      (insert (format "redraw %d" mouse-face-redraw-count)))
    (redisplay t)
    (write-region (number-to-string mouse-face-redraw-count) nil
                  (getenv "NEOMACS_GUI_STATE_JSON") nil 'silent)))

(switch-to-buffer (get-buffer-create "*mouse-face-redraw*"))
(dotimes (_ 8)
  (insert (propertize (make-string 40 ?x) 'mouse-face 'highlight) "\n"))
(insert "\n")
(goto-char (point-max))
(run-at-time 0.5 0.3 #'mouse-face-redraw-step)
(run-at-time 60 nil (lambda () (kill-emacs 2)))
