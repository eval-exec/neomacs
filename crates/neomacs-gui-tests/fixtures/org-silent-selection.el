;;; org-silent-selection.el --- Issue #379 -*- lexical-binding: t -*-

(require 'org)
(load (expand-file-name "org-typora-markers.el"
                        (file-name-directory load-file-name)) nil t)

(defun org-selection--write-atomic (path content)
  (let ((tmp (concat path ".tmp")))
    (with-temp-file tmp
      (insert content))
    (rename-file tmp path t)))

(defun org-selection--read-serial ()
  (let ((path (getenv "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE")))
    (when (and path (file-exists-p path))
      (condition-case nil
          (with-temp-buffer
            (insert-file-contents path)
            (read (current-buffer)))
        (error nil)))))

(defun org-selection--wait-readback (after-presentation)
  (condition-case err
      (let ((serial (org-selection--read-serial))
            (png (getenv "NEOMACS_DEBUG_SURFACE_READBACK_PNG"))
            (dest (concat (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON") ".png")))
        (if (and (integerp serial)
                 (> serial after-presentation)
                 png
                 (file-exists-p png)
                 (> (file-attribute-size (file-attributes png)) 0))
            (let ((tmp (concat dest ".tmp")))
              (copy-file png tmp t)
              (rename-file tmp dest t)
              (kill-emacs 0))
          (run-at-time 0.02 nil #'org-selection--wait-readback after-presentation)))
    (error
     (message "Org selection readback: %S" err)
     (kill-emacs 1))))

(setq inhibit-startup-screen t)

(defun org-selection--wait-ready ()
  (condition-case err
      (let ((buf (get-buffer "region.org")))
        (if (and (eq (frame-focus-state) t)
                 buf
                 (eq (window-buffer (selected-window)) buf)
                 (with-current-buffer buf
                   (commandp (key-binding (kbd "C-c t")))))
            (org-selection--write-atomic (getenv "NEOMACS_SELECTION_READY") "ready\n")
          (run-at-time 0.02 nil #'org-selection--wait-ready)))
    (error
     (message "Org silent selection readiness: %S" err)
     (kill-emacs 1))))

(defun org-selection--setup ()
  (condition-case err
      (progn
        (switch-to-buffer (get-buffer-create "region.org"))
        (org-mode)
        (insert "Plain first\n*bold* and /italic/\nPlain last\n")
        (setq-local org-hide-emphasis-markers t)
        (font-lock-ensure)
        (goto-char (point-min))
        (set-face-background 'region "red")
        ;; Rust supplies real native keyboard input after observed readiness.
        (local-set-key
         (kbd "C-c t")
         (lambda ()
           (interactive)
           (condition-case err
               (progn
                 (unless (region-active-p)
                   (error "Region deactivated by silent emphasis-marker updates"))
                 (redisplay t)
                 (let* ((raw (neomacs--frame-snapshot nil 'json))
                        (doc (json-parse-string raw :object-type 'alist :array-type 'list))
                        (frame (car (alist-get 'frames doc)))
                        (after (alist-get 'presentation_id frame)))
                   (unless (integerp after)
                     (error "Missing diagnostic presentation_id: %S" frame))
                   (org-selection--write-atomic
                    (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON") raw)
                   ;; Diagnostics discard `after`; force a fresh presentation
                   ;; and wait for surface readback serial > `after` instead of
                   ;; sleeping blindly for 1s.
                   (force-window-update (selected-window))
                   (redisplay t)
                   (run-at-time 0.02 nil #'org-selection--wait-readback after)))
             (error
              (message "Org selection capture: %S" err)
              (kill-emacs 1)))))
        (redisplay t)
        (run-at-time 0.02 nil #'org-selection--wait-ready))
    (error
     (message "Org silent selection regression: %S" err)
     (kill-emacs 1))))

(add-hook 'window-setup-hook #'org-selection--setup)
