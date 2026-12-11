;;; image-face-context.el --- Remapped and overlay image faces -*- lexical-binding: t; -*-
(require 'image)
(require 'json)
(setq inhibit-startup-screen t initial-scratch-message nil create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)
(setq-default mode-line-format nil header-line-format nil tab-line-format nil
              cursor-type nil)
(set-face-attribute 'default nil :family "DejaVu Sans Mono" :height 120
                    :foreground "#ffffff" :background "#000000")

(defvar image-context-deadline (+ (float-time) 20))

(defun image-context-write (state)
  (let* ((path (getenv "NEOMACS_GUI_STATE_JSON"))
         (pending (concat path ".pending")))
    (with-temp-file pending (insert (json-encode state)))
    (rename-file pending path t)))

(defun image-context-fail (err)
  (image-context-write `((failure . ,(prin1-to-string err))))
  (kill-emacs 1))

(defun image-context-read-serial (path)
  (when (and path (file-regular-p path))
    (condition-case nil
        (with-temp-buffer
          (insert-file-contents path)
          (let ((serial (read (current-buffer))))
            (and (integerp serial) (> serial 0) serial)))
      (error nil))))

(defun image-context-size (spec)
  (let ((size (image-size spec t))) (vector (car size) (cdr size))))

(defun image-context-text-size (window from to x-limit)
  (let ((size (window-text-pixel-size window from to x-limit)))
    (vector (car size) (cdr size))))

(defun image-context-font-control (window remapping face)
  ;; The image queries happen first. Then realize the identical face on plain
  ;; text to prove the opened font without making image readiness depend on it.
  (let ((buffer (generate-new-buffer " *image-context-font*")))
    (unwind-protect
        (save-window-excursion
          (set-window-buffer window buffer)
          (with-current-buffer buffer
            (setq-local face-remapping-alist remapping)
            (insert (propertize "s" 'face face))
            (redisplay t)
            (let* ((font (font-at 1 window)) (info (and font (font-info font))))
              (unless (and info (> (aref info 2) 0))
                (error "Image-context face has no opened font"))
              (aref info 2))))
      (kill-buffer buffer))))

(defun image-context-case (kind spec order flush)
  (let ((window (selected-window))
        (buffer (generate-new-buffer " *image-context-case*")) rows overlay)
    (unwind-protect
        (save-window-excursion
          (set-window-buffer window buffer)
          (set-window-hscroll window 0)
          (with-current-buffer buffer
            (setq-local truncate-lines t face-remapping-alist nil line-spacing nil)
            (insert "x")
            (if (eq kind 'remap-direct)
                (put-text-property 1 2 'display spec)
              (setq overlay (make-overlay 1 1 buffer)))
            (dolist (tall order)
              (when flush (image-flush spec))
              (setq-local face-remapping-alist
                          (when (and tall (memq kind '(remap-direct remap-before)))
                            '((default (:height 3.0) default))))
              (let ((face (when (and tall (memq kind '(own-before own-after)))
                            '(:height 3.0))))
                (when overlay
                  (overlay-put overlay (if (eq kind 'own-after) 'after-string 'before-string)
                               (propertize "s" 'display spec 'face face)))
                (let ((image-before (image-context-size spec))
                      ;; With an overlay at FROM, explicit X-LIMIT reaches the
                      ;; core fallback; nil remains the canonical query control.
                      (limited-before (image-context-text-size window 1 2 t))
                      (unlimited-before (image-context-text-size window 1 2 nil)))
                  (redisplay t)
                  (let ((limited-after (image-context-text-size window 1 2 t))
                        (unlimited-after (image-context-text-size window 1 2 nil))
                        (image-after (image-context-size spec)))
                    (push `((tall . ,(if tall t :json-false))
                            (image-before . ,image-before) (image-after . ,image-after)
                            (limited-before . ,limited-before) (limited-after . ,limited-after)
                            (unlimited-before . ,unlimited-before) (unlimited-after . ,unlimited-after)
                            (font-pixels . ,(image-context-font-control
                                             window face-remapping-alist face))) rows)))))))
      (when overlay (delete-overlay overlay))
      (kill-buffer buffer))
    `((kind . ,(symbol-name kind)) (flush . ,(if flush t :json-false))
      (rows . ,(vconcat (nreverse rows))))))

(defun image-context-scenarios (kinds)
  (let* ((svg "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2em\" height=\"1em\"><rect width=\"100%\" height=\"100%\" fill=\"red\"/></svg>")
         (spec (create-image svg 'svg t :scale 1)) cases)
    (dolist (kind kinds)
      (push (image-context-case kind spec '(nil t nil t) nil) cases)
      (push (image-context-case kind spec '(t nil t nil) nil) cases)
      (push (image-context-case kind spec '(nil t nil t) t) cases))
    (vconcat (nreverse cases))))

(defun image-context-remap ()
  (image-context-scenarios '(remap-direct)))

(defun image-context-overlay ()
  (image-context-scenarios '(own-before own-after remap-before)))

(defun image-context-run ()
  (condition-case err
      (let* ((scenario (getenv "NEOMACS_IMAGE_CONTEXT_SCENARIO"))
             (info (font-info (face-font 'default)))
             (rows (cond
                    ((equal scenario "remap") (image-context-remap))
                    ((equal scenario "overlay") (image-context-overlay))
                    (t (error "Unknown image context scenario: %S" scenario)))))
        (image-context-write
         `((scenario . ,scenario) (graphic . ,(if (display-graphic-p) t :json-false))
           (font-pixels . ,(aref info 2)) (font . ,(face-font 'default))
           (rows . ,rows)))
        (kill-emacs 0))
    (error (image-context-fail err))))

(defun image-context-await-native-frame ()
  ;; Start only after a real presentation, without waiting for any image size.
  (condition-case err
      (cond
       ((image-context-read-serial
         (getenv "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE"))
        (image-context-run))
       ((>= (float-time) image-context-deadline)
        (error "No initial native presentation receipt"))
       (t (run-at-time 0.02 nil #'image-context-await-native-frame)))
    (error (image-context-fail err))))

(if (equal (getenv "NEOMACS_IMAGE_CONTEXT_NATIVE") "1")
    (run-at-time 0 nil #'image-context-await-native-frame)
  (run-at-time 0 nil #'image-context-run))
