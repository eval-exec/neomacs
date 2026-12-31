;;; native-contract.el --- Application-menu Preferences witness -*- lexical-binding: t -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(defvar neomacs-prefs-base (getenv "NEOMACS_PREFS_LISP"))
(defvar neomacs-prefs-defaults
  (list (key-binding [ns-show-prefs])
        (key-binding [?\s-,])
        (get 'ns-show-prefs 'non-key-event)))
(defun neomacs-prefs-write (suffix value)
  (let ((tmp (concat neomacs-prefs-base suffix ".tmp")))
    (with-temp-file tmp (prin1 value (current-buffer)))
    (rename-file tmp (concat neomacs-prefs-base suffix) t)))
(defun neomacs-prefs-record (route)
  (neomacs-prefs-write
   ".result"
   (list neomacs-prefs-defaults
         route this-command last-command-event (this-command-keys-vector)
         (and (get-buffer "*Customize Group: Emacs*") t))))
(defun neomacs-prefs-item ()
  (interactive)
  (neomacs-prefs-record 'item))
(defun neomacs-prefs-key ()
  (interactive)
  (neomacs-prefs-record 'key))
(pcase (getenv "NEOMACS_PREFS_MODE")
  ;; The default bindings: the command the item runs is `customize' itself.
  ("default"
   (advice-add 'customize :after (lambda (&rest _) (neomacs-prefs-record 'default))))
  ;; Separate bindings show which of the two the native item uses.
  ("rebound"
   (global-set-key [ns-show-prefs] #'neomacs-prefs-item)
   (global-set-key [?\s-,] #'neomacs-prefs-key)))
(run-at-time 0.5 nil
             (lambda ()
               (redisplay t)
               (neomacs-prefs-write
                ".ready" (list (emacs-pid) (format "%s" window-system)))))
