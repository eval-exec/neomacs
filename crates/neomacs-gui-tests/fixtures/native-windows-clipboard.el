;;; native-windows-clipboard.el --- Windows clipboard CRLF/coding contract -*- lexical-binding: t -*-

(require 'json)

(setq inhibit-startup-screen t
      initial-scratch-message nil
      create-lockfiles nil)

(defvar neomacs-win-clip--dir
  (or (getenv "NEOMACS_WINDOWS_CLIPBOARD_CONTROL")
      (error "NEOMACS_WINDOWS_CLIPBOARD_CONTROL must be set")))

(defun neomacs-win-clip--write-atomic (path content)
  (let ((tmp (concat path ".tmp")))
    (with-temp-file tmp
      (let ((coding-system-for-write 'utf-8-unix))
        (insert content)))
    (rename-file tmp path t)))

(defun neomacs-win-clip--run-loop ()
  (let ((ready-path (expand-file-name "ready.txt" neomacs-win-clip--dir))
        (done-path (expand-file-name "done.txt" neomacs-win-clip--dir))
        (step-file (expand-file-name "step.el" neomacs-win-clip--dir))
        (result-file (expand-file-name "result.json" neomacs-win-clip--dir))
        (steps 0)
        (deadline (+ (float-time) 45.0)))
    (neomacs-win-clip--write-atomic
     ready-path
     (json-encode
      `((window-system . ,(format "%s" window-system))
        (system-type . ,(format "%s" system-type))
        (selection-coding-system . ,(format "%s" selection-coding-system)))))
    (while (and (not (file-exists-p done-path))
                (< (float-time) deadline))
      (if (file-exists-p step-file)
          (let ((payload
                 (condition-case err
                     (let* ((form-text (with-temp-buffer
                                         (insert-file-contents step-file)
                                         (buffer-string)))
                            (val (eval (read form-text) t)))
                       `((ok . t) (value . ,val)))
                   (error
                    `((ok . :json-false)
                      (error . ,(format "%S" err)))))))
            (delete-file step-file)
            (neomacs-win-clip--write-atomic result-file (json-encode payload))
            (setq steps (1+ steps)))
        (sleep-for 0.02)))
    (let ((state-path (getenv "NEOMACS_GUI_STATE_JSON")))
      (when state-path
        (neomacs-win-clip--write-atomic
         state-path
         (json-encode `((contract . "native-windows-clipboard")
                        (steps . ,steps)
                        (completed . ,(if (file-exists-p done-path) t :json-false)))))))
    (kill-emacs (if (file-exists-p done-path) 0 1))))

(run-at-time 0.4 nil #'neomacs-win-clip--run-loop)
