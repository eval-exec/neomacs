;;; Public multi-frame compact geometry regression. -*- lexical-binding: t; -*-
(defvar compact-bar-mode nil)
(defvar compact-test-frame nil)
(defun compact-test-snapshot (tag)
  (neomacs--write-frame-snapshot
   (concat (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON") "." tag)
   compact-test-frame 'json))
(defun compact-test-finish ()
  (condition-case err
      (progn
        (compact-test-snapshot "font")
        (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON") (insert "{}"))
        (kill-emacs 0))
    (error
     (message "Compact frame geometry finish error: %S" err)
     (kill-emacs 1))))
(defun compact-test-font ()
  (condition-case err
      (progn
        (compact-test-snapshot "renamed")
        (let* ((current (face-font 'default compact-test-frame))
               (family (or (and (fontp current) (font-get current :family))
                           (if (eq system-type 'darwin) "Menlo" "DejaVu Sans Mono"))))
          (set-frame-font (font-spec :family family :size 28)
                          t (list compact-test-frame) t))
        (run-with-timer 1 nil #'compact-test-finish))
    (error
     (message "Compact frame geometry font error: %S" err)
     (kill-emacs 1))))
(defun compact-test-rename ()
  (set-frame-parameter compact-test-frame 'name "renamed-unselected")
  (run-with-timer 1 nil #'compact-test-font))
(defun compact-test-select-other ()
  (compact-test-snapshot "before")
  (select-frame (make-frame '((name . "other-frame"))))
  (run-with-timer 1 nil #'compact-test-rename))
(run-with-timer
 2 nil
 (lambda ()
   (setq compact-test-frame (selected-frame))
   (set-default 'compact-bar-mode t)
   (force-mode-line-update t)
   (run-with-timer 1 nil #'compact-test-select-other)))
