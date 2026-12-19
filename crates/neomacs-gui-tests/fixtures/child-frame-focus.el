;;; child-frame-focus.el --- Issue #1123 GUI child-frame focus fixture -*- lexical-binding: t; -*-

(require 'json)

(defconst neomacs-cf-control-dir
  (or (getenv "NEOMACS_GUI_FOCUS_CONTROL")
      (error "NEOMACS_GUI_FOCUS_CONTROL is unset")))

(defconst neomacs-cf-state-file
  (expand-file-name "state.json" neomacs-cf-control-dir))

(defconst neomacs-cf-stop-file
  (expand-file-name "stop" neomacs-cf-control-dir))

(defvar neomacs-cf-parent-buf nil)
(defvar neomacs-cf-child nil)
(defvar neomacs-cf-stage "init")
(defvar neomacs-cf-child-events nil)
(defvar neomacs-cf-stop-timer nil)

(defun neomacs-cf--write-state ()
  (let ((tmp (concat neomacs-cf-state-file ".tmp")))
    (with-temp-file tmp
      (insert
       (json-encode
        `((pid . ,(emacs-pid))
          (stage . ,neomacs-cf-stage)
          (parent_text . ,(if (buffer-live-p neomacs-cf-parent-buf)
                              (with-current-buffer neomacs-cf-parent-buf
                                (buffer-string))
                            ""))
          (child_live . ,(if (frame-live-p neomacs-cf-child) t :json-false))
          (selected_is_child . ,(if (and (frame-live-p neomacs-cf-child)
                                         (eq (selected-frame) neomacs-cf-child))
                                    t :json-false))
          (child_events . ,(vconcat (reverse neomacs-cf-child-events)))))))
    (rename-file tmp neomacs-cf-state-file t)))

(defun neomacs-cf--open-child (label no-accept-focus)
  (let* ((buf (get-buffer-create (format " *cf-child-%s*" label)))
         (parent (selected-frame))
         (child (make-frame
                 `((parent-frame . ,parent)
                   (minibuffer . nil)
                   (no-accept-focus . ,no-accept-focus)
                   (width . 32)
                   (height . 8)
                   (left . 40)
                   (top . 40)
                   (visibility . t)))))
    (setq neomacs-cf-child child)
    (with-current-buffer buf
      (erase-buffer)
      (insert (format "child-%s" label))
      (let ((map (make-sparse-keymap)))
        (define-key map (kbd "q")
          (lambda ()
            (interactive)
            (push (format "%s:q:%s" label (buffer-name)) neomacs-cf-child-events)
            (when (frame-live-p neomacs-cf-child)
              (delete-frame neomacs-cf-child))
            (neomacs-cf--write-state)))
        (define-key map (kbd "C-g")
          (lambda ()
            (interactive)
            (push (format "%s:C-g:%s" label (buffer-name)) neomacs-cf-child-events)
            (when (frame-live-p neomacs-cf-child)
              (delete-frame neomacs-cf-child))
            (neomacs-cf--write-state)))
        (use-local-map map)))
    (set-window-buffer (frame-root-window child) buf)
    (select-frame-set-input-focus child)
    (redisplay t)))

(defun neomacs-cf--poll-commands ()
  (cond
   ((file-exists-p neomacs-cf-stop-file)
    (when (timerp neomacs-cf-stop-timer)
      (cancel-timer neomacs-cf-stop-timer))
    (neomacs-cf--write-state)
    (kill-emacs 0))
   ((file-exists-p (expand-file-name "open-focusable" neomacs-cf-control-dir))
    (delete-file (expand-file-name "open-focusable" neomacs-cf-control-dir))
    (neomacs-cf--open-child "focusable" nil)
    (setq neomacs-cf-stage "focusable-open")
    (neomacs-cf--write-state))
   ((file-exists-p (expand-file-name "open-no-accept" neomacs-cf-control-dir))
    (delete-file (expand-file-name "open-no-accept" neomacs-cf-control-dir))
    (neomacs-cf--open-child "no-accept" t)
    (setq neomacs-cf-stage "no-accept-open")
    (neomacs-cf--write-state))))

(defun neomacs-cf--setup ()
  (setq inhibit-startup-screen t)
  (setq neomacs-cf-parent-buf (get-buffer-create "*cf-parent*"))
  (switch-to-buffer neomacs-cf-parent-buf)
  (erase-buffer)
  (add-hook 'post-command-hook #'neomacs-cf--write-state)
  (setq neomacs-cf-stop-timer
        (run-with-timer 0.05 0.05 #'neomacs-cf--poll-commands))
  (setq neomacs-cf-stage "ready")
  (neomacs-cf--write-state))

(add-hook 'emacs-startup-hook #'neomacs-cf--setup)
