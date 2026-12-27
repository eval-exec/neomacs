;;; extended-keysyms.el --- Observe real native key binding dispatch -*- lexical-binding: t -*-
(require 'json)
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar extended-keysyms-observations nil)
(defvar extended-keysyms-finished nil)
(defvar extended-keysyms-prepared nil)
(defvar extended-keysyms-ready-published nil)
(defvar extended-keysyms-ready-timer nil)

(defun extended-keysyms-finish ()
  (unless extended-keysyms-finished
    (setq extended-keysyms-finished t)
    (when (timerp extended-keysyms-ready-timer)
      (cancel-timer extended-keysyms-ready-timer)
      (setq extended-keysyms-ready-timer nil))
    (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
      (insert (json-encode
               `((observations . ,(vconcat (nreverse extended-keysyms-observations)))))))
    (when (and (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON")
               (fboundp 'neomacs--write-frame-snapshot))
      (neomacs--write-frame-snapshot
       (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON") t 'json))
    (run-at-time 0.3 nil (lambda () (kill-emacs 0)))))

(defun extended-keysyms-record ()
  (interactive)
  (push (vector (symbol-name last-command-event)
                (key-description (this-command-keys-vector)))
        extended-keysyms-observations)
  (insert (format "%s\n" last-command-event))
  (when (= (length extended-keysyms-observations) 33)
    (run-at-time 0.3 nil #'extended-keysyms-finish)))

;; Configure bindings during startup, as user init files do. Installing a
;; different buffer's local map from a timer would also exercise map refresh
;; while the command reader is already waiting, which is a separate contract.
(dolist (event (append (mapcar (lambda (n) (intern (format "f%d" n)))
                             (number-sequence 13 35))
                      '(undo redo menu XF86Back XF86Forward XF86Copy XF86Cut XF86Paste XF86Assistant
                        C-S-f20)))
  (global-set-key (vector event) #'extended-keysyms-record))

(defun extended-keysyms-publish-ready ()
  (unless extended-keysyms-ready-published
    (setq extended-keysyms-ready-published t)
    (when (timerp extended-keysyms-ready-timer)
      (cancel-timer extended-keysyms-ready-timer)
      (setq extended-keysyms-ready-timer nil))
    (redisplay t)
    (let* ((ready (getenv "NEOMACS_EXTENDED_KEYS_READY"))
           (tmp (concat ready ".tmp")))
      (with-temp-file tmp
        (insert (number-to-string (emacs-pid))))
      (rename-file tmp ready t))
    ;; Flush partial observations as well: a silently dropped key must fail the
    ;; state assertion rather than leave the editor waiting indefinitely.
    (run-at-time 30 nil #'extended-keysyms-finish)))

(defun extended-keysyms-poll-ready ()
  (unless extended-keysyms-prepared
    (setq extended-keysyms-prepared t)
    (switch-to-buffer (get-buffer-create "*extended-keysyms*"))
    (erase-buffer)
    (insert "Native extended-key bindings:\n")
    (modify-frame-parameters nil '((name . "extended-keysyms") (title . "extended-keysyms")))
    (redisplay t))
  (let ((wait-focus (getenv "NEOMACS_EXTENDED_KEYS_WAIT_FOCUS")))
    (when (or (null wait-focus)
              (string-empty-p wait-focus)
              (and (fboundp 'frame-focus-state)
                   (eq (frame-focus-state) t)))
      (extended-keysyms-publish-ready))))

;; Settle on observed readiness (initial buffer/redisplay, plus Wayland
;; `frame-focus-state' = t proving `wl_keyboard' is bound and focused) instead
;; of a fixed startup sleep.
(setq extended-keysyms-ready-timer
      (run-with-timer 0.05 0.05 #'extended-keysyms-poll-ready))
