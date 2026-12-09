;;; image-face-metrics.el --- Displaying-face SVG dimensions -*- lexical-binding: t; -*-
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

(defvar image-face-state nil)
(defvar image-face-deadline 0)

(defun image-face-write-state ()
  (let* ((path (getenv "NEOMACS_GUI_STATE_JSON"))
         (pending (concat path ".pending")))
    (with-temp-file pending (insert (json-encode image-face-state)))
    (rename-file pending path t)))

(defun image-face-fail (err)
  (setq image-face-state `((failure . ,(prin1-to-string err))))
  (image-face-write-state)
  (kill-emacs 1))

(defun image-face-read-serial (path)
  (when (and path (file-regular-p path))
    (condition-case nil
        (with-temp-buffer
          (insert-file-contents path)
          (let ((serial (read (current-buffer))))
            (and (integerp serial) (> serial 0) serial)))
      (error nil))))

(defun image-face-size (spec)
  (let ((size (image-size spec t))) (vector (car size) (cdr size))))

(defun image-face-text-size (window)
  (let ((size (window-text-pixel-size window 1 2 t)))
    (vector (car size) (cdr size))))

(defun image-face-case (kind spec order flush)
  (let ((window (selected-window))
        (buffer (generate-new-buffer " *image-face-metrics*")) rows)
    (unwind-protect
        (save-window-excursion
          (set-window-buffer window buffer)
          (set-window-hscroll window 0)
          (with-current-buffer buffer
            (setq-local truncate-lines t face-remapping-alist nil line-spacing nil)
            (insert (propertize "x" 'display
                                (cond
                                 ((member kind '("space-width" "space-spec-em-width")) (list 'space :width spec))
                                 ((equal kind "space-align-to") (list 'space :align-to spec))
                                 ((member kind '("space-height" "space-spec-em-height")) (list 'space :height spec))
                                 ((equal kind "space-numeric") (list 'space :width spec))
                                 (t spec))))
            (dolist (tall order)
              (when flush (image-flush spec))
              (put-text-property 1 2 'face (when tall '(:height 3.0)))
              (let ((image-before (image-face-size spec))
                    (text-before (image-face-text-size window)))
                (redisplay t)
                (push `((tall . ,(if tall t :json-false))
                        (image-before . ,image-before)
                        (text-before . ,text-before)
                        (text-after . ,(image-face-text-size window))
                        (image-after . ,(image-face-size spec))) rows)))))
      (kill-buffer buffer))
    `((kind . ,kind) (flush . ,(if flush t :json-false))
      (rows . ,(vconcat (nreverse rows))))))

(defun image-face-fractional (spec &optional source)
  ;; Observe before explicit font queries, then verify the actual opened size.
  (let ((window (selected-window))
        (buffer (generate-new-buffer " *image-face-fractional*")) rows)
    (unwind-protect
        (save-window-excursion
          (set-window-buffer window buffer)
          (with-current-buffer buffer
            (setq-local truncate-lines t face-remapping-alist nil line-spacing nil)
            (insert "x")
            (dolist (factor '(1.1 1.125 1.13 1.1))
              (let* ((face (intern (format "image-face-fractional-%s-%s"
                                          (or source 'svg) factor)))
                     (display (if (eq source 'space) (list 'space :width spec) spec)))
                (make-face face)
                (set-face-attribute face nil :inherit 'default :height factor)
                (put-text-property 1 2 'face face)
                (put-text-property 1 2 'display display)
                (let ((first (image-face-text-size window)))
                  (put-text-property 1 2 'display nil)
                  (redisplay t)
                  (let* ((font (font-at 1 window))
                         (info (and font (font-info font))))
                    (unless (and info (> (aref info 2) 0))
                      (error "Fractional face has no opened font: %S" factor))
                    (put-text-property 1 2 'display display)
                    (let ((before (image-face-text-size window)))
                      (redisplay t)
                      (push `((factor . ,factor) (font-pixels . ,(aref info 2))
                              (image-size . ,(image-face-size spec))
                              (text-first . ,first) (text-before . ,before)
                              (text-after . ,(image-face-text-size window))) rows))))))))
      (kill-buffer buffer))
    (vconcat (nreverse rows))))

(defun image-face-await-ack ()
  (condition-case err
      (let ((serial (image-face-read-serial (getenv "NEOMACS_IMAGE_FACE_ACK_FILE")))
            (target (cdr (assq 'target-serial image-face-state))))
        (cond
         ((and serial (>= serial target))
          (push (cons 'observed-serial serial) image-face-state)
          (image-face-write-state)
          (kill-emacs 0))
         ((>= (float-time) image-face-deadline)
          (error "No fresh SVG ink acknowledgement: target=%S" target))
         (t (run-at-time 0.02 nil #'image-face-await-ack))))
    (error (image-face-fail err))))

(defun image-face-run ()
  (condition-case err
      (let* ((em-svg "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2em\" height=\"1em\"><rect width=\"100%\" height=\"100%\" fill=\"red\"/></svg>")
             (viewbox-svg "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2em\" height=\"1em\" viewBox=\"0 0 64 32\"><rect width=\"64\" height=\"32\" fill=\"red\"/></svg>")
             (empty-svg "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2em\" height=\"1em\"/>")
             (inline-svg "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2em\" height=\"1em\" style=\"font-size:10px\"><rect width=\"100%\" height=\"100%\" fill=\"red\"/></svg>")
             (attribute-svg "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2em\" height=\"1em\" font-size=\"10px\"><rect width=\"100%\" height=\"100%\" fill=\"red\"/></svg>")
             (relative-attribute-svg "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2em\" height=\"1em\" font-size=\"2em\"><rect width=\"100%\" height=\"100%\" fill=\"red\"/></svg>")
             (near-integer-svg "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1.99999999em\" height=\"1em\"/>")
             (numeric-svg "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"32\"><rect width=\"100%\" height=\"100%\" fill=\"red\"/></svg>")
             (paint-svg "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2em\" height=\"1em\"><rect width=\"100%\" height=\"100%\" fill=\"#ff00ff\"/></svg>")
             (cases (list (cons "intrinsic-em" (create-image em-svg 'svg t :scale 1))
                          (cons "intrinsic-em-viewbox" (create-image viewbox-svg 'svg t :scale 1))
                          (cons "empty-em" (create-image empty-svg 'svg t :scale 1))
                          (cons "inline-font" (create-image inline-svg 'svg t :scale 1))
                          (cons "font-attribute" (create-image attribute-svg 'svg t :scale 1))
                          (cons "relative-font-attribute" (create-image relative-attribute-svg 'svg t :scale 1))
                          (cons "near-integer-em" (create-image near-integer-svg 'svg t :scale 1))
                          (cons "space-width" (create-image em-svg 'svg t :scale 1))
                          (cons "space-align-to" (create-image em-svg 'svg t :scale 1))
                          (cons "space-height" (create-image em-svg 'svg t :scale 1))
                          (cons "space-numeric" (create-image numeric-svg 'svg t :scale 1))
                          (cons "space-spec-em-width" (create-image numeric-svg 'svg t :height '(1.25 . em) :scale 1))
                          (cons "space-spec-em-height" (create-image numeric-svg 'svg t :height '(1.25 . em) :scale 1))
                          (cons "numeric" (create-image numeric-svg 'svg t :scale 1))
                          (cons "spec-em" (create-image numeric-svg 'svg t
                                                         :height '(2 . em) :scale 1))))
             (normal '(nil t nil t)) (reversed '(t nil t nil)) rows
             (info (font-info (face-font 'default)))
             (paint-image (create-image paint-svg 'svg t :scale 1)))
        (unless (and (vectorp info) (> (aref info 2) 0))
          (error "DejaVu Sans Mono must realize a positive pixel size"))
        (dolist (case cases)
          (push (image-face-case (car case) (cdr case) normal nil) rows)
          (push (image-face-case (car case) (cdr case) reversed nil) rows)
          (push (image-face-case (car case) (cdr case) normal t) rows))
        (switch-to-buffer (get-buffer-create "*image-face-painted*"))
        (delete-other-windows)
        (erase-buffer)
        (setq-local cursor-type nil mode-line-format nil header-line-format nil
                    face-remapping-alist nil line-spacing nil truncate-lines t)
        (insert (propertize "x" 'display paint-image 'face '(:height 3.0)))
        (insert "\n")
        (goto-char (point-max))
        (setq image-face-state
              `((font-pixels . ,(aref info 2))
                (font . ,(face-font 'default))
                (cases . ,(vconcat (nreverse rows)))
                (fractional . ,(image-face-fractional (cdar cases)))
                (fractional-spec-em . ,(image-face-fractional
                                        (create-image numeric-svg 'svg t :height '(1.3 . em) :scale 1)
                                        'spec-image))
                (fractional-space-spec-em . ,(image-face-fractional
                                              (create-image numeric-svg 'svg t :height '(1.25 . em) :scale 1)
                                              'space))
                (paint-image-size . ,(image-face-size paint-image))
                (paint-text-size . ,(image-face-text-size (selected-window)))
                (frame-size . ,(vector (frame-pixel-width) (frame-pixel-height)))))
        (redisplay t)
        (if (equal (getenv "NEOMACS_IMAGE_FACE_NATIVE") "1")
            (let* ((debug (json-parse-string
                           (neomacs--frame-snapshot nil 'display-debug)
                           :object-type 'alist))
                   (target (cdr (assq 'last_interaction_presentation debug))))
              (unless (and (integerp target) (> target 0))
                (error "Final redisplay has no positive presentation ID: %S" target))
              (push (cons 'target-serial target) image-face-state)
              (image-face-write-state)
              (setq image-face-deadline (+ (float-time) 20))
              (run-at-time 0 nil #'image-face-await-ack))
          (let ((coding-system-for-write 'no-conversion))
            (with-temp-file (getenv "NEOMACS_DEBUG_SURFACE_READBACK_PNG")
              (set-buffer-multibyte nil)
              (insert (x-export-frames nil 'png))))
          (image-face-write-state)
          (kill-emacs 0)))
    (error (image-face-fail err))))

(defun image-face-await-native-frame ()
  ;; A presentation receipt, independent of the dimensions under test, proves
  ;; that the native frame exists before public image/layout queries begin.
  (condition-case err
      (cond
       ((image-face-read-serial
         (getenv "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE"))
        (image-face-run))
       ((>= (float-time) image-face-deadline)
        (error "No initial native presentation receipt"))
       (t (run-at-time 0.02 nil #'image-face-await-native-frame)))
    (error (image-face-fail err))))

(if (equal (getenv "NEOMACS_IMAGE_FACE_NATIVE") "1")
    (progn
      (setq image-face-deadline (+ (float-time) 20))
      (run-at-time 0 nil #'image-face-await-native-frame))
  (run-at-time 0 nil #'image-face-run))
