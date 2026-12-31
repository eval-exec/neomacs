;;; exwm-interactive-probe.el --- keyboard input after EXWM grab/requeue -*- lexical-binding: t; -*-

;;; Commentary:
;;
;; Starts EXWM on the initial frame, publishes READY once its XELB connection
;; is live, then launches xterm through `start-process-shell-command' (the
;; same path as EXWM's global `s-&' binding).  The Rust harness drives the
;; grabbed-key sequence (`C-x 2') with xdotool and verifies the client
;; geometry changes before any pointer event.

;;; Code:

(let ((dir (file-name-directory (or load-file-name buffer-file-name))))
  (load (expand-file-name "exwm-harness-lib" dir)))

(exwm-harness-load-path)
(require 'exwm)

(defvar exwm-interactive-probe--out (getenv "EXWM_INTERACTIVE_OUT")
  "File where the probe appends READY lines.")

(defun exwm-interactive-probe--log (fmt &rest args)
  (let ((line (concat (apply #'format fmt args) "\n")))
    (when exwm-interactive-probe--out
      (write-region line nil exwm-interactive-probe--out t 'silent))
    ;; In a GUI session `princ' with default `standard-output' writes into the
    ;; echo area, whose trailing newline grows the minibuffer by a line and
    ;; shrinks the tiled client until the next command clears the echo area.
    (when noninteractive
      (princ line)
      (flush-standard-output))))

(defun exwm-interactive-probe--start ()
  "Start EXWM, publish READY, and launch xterm through EXWM's s-& binding."
  (condition-case err
      (progn
        (setq exwm-workspace-number 1)
        (setq exwm-input-global-keys
              `(([?\s-r] . exwm-reset)
                ([?\s-&] . (lambda (command)
                             (interactive (list (read-shell-command "$ ")))
                             (start-process-shell-command command nil command)))))
        ;; GNU's `minibuffer-inactive-mode-map' binds `[mouse-1]' to
        ;; `view-echo-area-messages', which calls `display-buffer' and splits a
        ;; 160-column window horizontally.  The harness clicks the minibuffer
        ;; afterwards only to prove the X11 pointer event does not flush a
        ;; deferred C-x 2 split, so keep that click a no-op here.
        (define-key minibuffer-inactive-mode-map [mouse-1] #'ignore)
        ;; Record that the requeued C-x 2 actually reached Emacs and invoked the
        ;; split command, independently of any geometry change.
        (advice-add 'split-window :before
                    (lambda (&rest _)
                      (exwm-interactive-probe--log "SPLIT-COMMAND")))
        (exwm-wm-mode 1)
        (let ((deadline (+ (float-time) 15)))
          (while (and (< (float-time) deadline)
                      (not (and (boundp 'exwm--root) exwm--root)))
            (sleep-for 0.1)))
        (unless (and (boundp 'exwm--root) exwm--root)
          (error "EXWM did not initialize"))
        ;; Start the client exactly where the EXWM global binding would: a
        ;; shell process in Emacs' own environment.
        (exwm-interactive-probe--log "READY")
        (start-process-shell-command
         "exwm-interactive-xterm" nil "exec xterm -title exwm-interactive-xterm"))
    (error
     (exwm-interactive-probe--log "HARNESS-RESULT: exwm-interactive-input FAIL: %S" err)
     (kill-emacs 1))))

(run-with-timer 0.5 nil #'exwm-interactive-probe--start)

(provide 'exwm-interactive-probe)
;;; exwm-interactive-probe.el ends here
