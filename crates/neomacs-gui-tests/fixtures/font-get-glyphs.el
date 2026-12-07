;;; font-get-glyphs.el --- Opened-font glyph metrics -*- lexical-binding: t; -*-
(require 'json)
(setq inhibit-startup-screen t initial-scratch-message nil create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)
(setq-default mode-line-format nil header-line-format nil tab-line-format nil
              cursor-type nil)

(defvar glyph938-state nil)
(defvar glyph938-deadline 0)

(defvar glyph938-font nil)

(defun glyph938-stable (value)
  ;; Preserve complete condition/data while making opaque buffer/marker
  ;; references independent of each editor's object printer.
  (cond ((bufferp value) (list 'buffer (buffer-name value)))
        ((markerp value) (list 'marker (marker-position value)))
        ((vectorp value) (apply #'vector (mapcar #'glyph938-stable value)))
        ((consp value) (cons (glyph938-stable (car value))
                             (glyph938-stable (cdr value))))
        (t value)))

;; Exact call pattern from casouri/valign at
;; 2cbf734a8818607cf8826dd402f4239434879b74, valign.el:648–651.
;; The separate actual-package probe loads that revision's full source.
(defun glyph938-valign-width-of (string point)
  (aref (aref (font-get-glyphs (font-at point) 0 1 string) 0) 4))

(defun glyph938-cases ()
  (vconcat
   (mapcar
    (lambda (case)
      `((name . ,(symbol-name (car case)))
        (outcome . ,(glyph938-result (lambda () (eval (cadr case)))))))
    '((reported-string-x (font-get-glyphs glyph938-font 0 1 "x"))
      (string-subrange (font-get-glyphs glyph938-font 1 3 "qxy"))
      (string-nil-bounds (font-get-glyphs glyph938-font nil nil "xy"))
      (string-negative (font-get-glyphs glyph938-font -2 -1 "qxy"))
      (string-empty (font-get-glyphs glyph938-font 1 1 "xy"))
      (string-reversed (font-get-glyphs glyph938-font 2 1 "xy"))
      (string-range-error (font-get-glyphs glyph938-font -4 nil "xy"))
      (string-float-error (font-get-glyphs glyph938-font 0.5 1 "xy"))
      (string-from-range-to-type-error (font-get-glyphs glyph938-font 99 'bad "xy"))
      (string-bignum-error (font-get-glyphs glyph938-font (+ most-positive-fixnum 1) 1 "xy"))
      (string-marker-error (font-get-glyphs glyph938-font (copy-marker 1) 1 "xy"))
      (vector-basic (font-get-glyphs glyph938-font 0 2 [120 121]))
      (vector-from-range-to-type-error (font-get-glyphs glyph938-font 99 'bad [120 121]))
      (vector-invalid-selected (font-get-glyphs glyph938-font 0 2 [120 bad]))
      (vector-invalid-outside (font-get-glyphs glyph938-font 1 2 [bad 120]))
      (vector-empty-invalid (font-get-glyphs glyph938-font 0 0 [bad]))
      (vector-nonunicode (font-get-glyphs glyph938-font 0 3 [#x110000 #x3fffff #xd800]))
      (vector-negative-char (font-get-glyphs glyph938-font 0 1 [-1]))
      (vector-large-char (font-get-glyphs glyph938-font 0 1 [#x400000]))
      (vector-negative-slice (font-get-glyphs glyph938-font -1 nil [120 121]))
      (current-buffer (font-get-glyphs glyph938-font 1 3))
      (current-reversed (font-get-glyphs glyph938-font 3 1 nil))
      (current-empty (font-get-glyphs glyph938-font 2 2 nil))
      (current-zero-error (font-get-glyphs glyph938-font 0 1 nil))
      (current-nil-error (font-get-glyphs glyph938-font nil 1 nil))
      (current-marker (font-get-glyphs glyph938-font (copy-marker 1) 3 nil))
      (current-detached-marker (font-get-glyphs glyph938-font (make-marker) 3 nil))
      (current-bignum-error (font-get-glyphs glyph938-font (+ most-positive-fixnum 1) 3 nil))
      (current-narrowed (save-restriction (narrow-to-region 2 3) (font-get-glyphs glyph938-font 2 3 nil)))
      (current-narrowed-error (save-restriction (narrow-to-region 2 3) (font-get-glyphs glyph938-font 1 3 nil)))
      (object-buffer-error (font-get-glyphs glyph938-font 0 1 (current-buffer)))
      (object-list-error (font-get-glyphs glyph938-font 0 1 '(120)))
      (object-boolvector-error (font-get-glyphs glyph938-font 0 1 (make-bool-vector 1 t)))
      (string-empty-current-buffer (with-temp-buffer (font-get-glyphs glyph938-font 0 1 "x")))
      (string-narrowed-current-buffer (save-restriction (narrow-to-region 2 2) (font-get-glyphs glyph938-font 0 1 "x")))
      (string-unibyte (font-get-glyphs glyph938-font 0 2 (unibyte-string 120 233)))
      (buffer-unibyte (with-temp-buffer (set-buffer-multibyte nil) (insert (unibyte-string 120 233)) (font-get-glyphs glyph938-font 1 3 nil)))
      (string-multibyte (font-get-glyphs glyph938-font 0 3 "xé中"))
      (metrics-controls (font-get-glyphs glyph938-font 0 7 " xgj|éα"))
      (no-shaping (font-get-glyphs glyph938-font 0 3 "ffi"))
      (valign-x (glyph938-valign-width-of "x" (point)))
      (valign-space (glyph938-valign-width-of " " (point)))
      (valign-bar (glyph938-valign-width-of "|" (point)))))))

(defun glyph938-retained-font (font)
  ;; Ambient face selection must not retarget an already opened font.
  (let ((height (face-attribute 'default :height))
        (before (glyph938-result
                 (lambda () (font-get-glyphs font 0 3 "xgj")))))
    (unwind-protect
        (progn
          (set-face-attribute 'default nil :family "DejaVu Sans" :height height)
          (redisplay t)
          (let ((ambient (font-at (point))))
            `((ambient-family . ,(format "%s" (font-get ambient :family)))
              (retained-family . ,(format "%s" (font-get font :family)))
              (retained-pixels . ,(aref (query-font font) 2))
              (before . ,before)
              (after . ,(glyph938-result
                         (lambda () (font-get-glyphs font 0 3 "xgj")))))))
      (set-face-attribute 'default nil :family "DejaVu Sans Mono" :height height)
      (redisplay t))))


(defun glyph938-write-state ()
  (let* ((path (getenv "NEOMACS_GUI_STATE_JSON"))
         (pending (concat path ".pending")))
    (with-temp-file pending (insert (json-encode glyph938-state)))
    (rename-file pending path t)))

(defun glyph938-fail (err)
  (setq glyph938-state `((failure . ,(prin1-to-string err))))
  (glyph938-write-state)
  (kill-emacs 1))

(defun glyph938-result (function)
  (condition-case err
      `((status . "ok") (value . ,(funcall function)))
    (error
     `((status . "error")
       (condition . ,(symbol-name (car err)))
       (data . ,(vconcat (mapcar (lambda (value)
                                   (prin1-to-string (glyph938-stable value)))
                                 (cdr err))))))))

(defun glyph938-run ()
  (condition-case err
      (progn
        (switch-to-buffer (get-buffer-create "*font-get-glyphs*"))
        (delete-other-windows)
        (erase-buffer)
        (insert "xYz")
        (goto-char (point-min))
        (set-face-attribute 'default nil :family "DejaVu Sans Mono" :height 113)
        (redisplay t)
        ;; Normalize the setup's point size once through query-font, so both
        ;; display DPIs open the same pixel size. This never consults the
        ;; font-get-glyphs result or waits for a desired glyph metric.
        (let* ((setup-font (font-at (point)))
               (pixels (and (fontp setup-font 'font-object)
                            (aref (query-font setup-font) 2))))
          (unless (and (integerp pixels) (> pixels 0))
            (error "No opened font for setup: %S" setup-font))
          (set-face-attribute 'default nil :height
                              (round (* 113 (/ 16.0 pixels)))))
        (redisplay t)
        (let* ((font (font-at (point)))
               (opened (fontp font 'font-object))
               (info (and opened (query-font font))))
          (setq glyph938-font font)
          (setq glyph938-state
                `((native-engine . ,(if (fboundp 'neomacs--frame-snapshot)
                                        t :json-false))
                  (graphic . ,(if (display-graphic-p) t :json-false))
                  (font-object . ,(if opened t :json-false))
                  (font-family . ,(and opened
                                       (format "%s" (font-get font :family))))
                  (font-file . ,(and info (aref info 1)))
                  (font-pixels . ,(and info (aref info 2)))
                  (cases . ,(glyph938-cases))
                  (retained-font . ,(glyph938-retained-font font))))
          (glyph938-write-state)
          (kill-emacs 0)))
    (error (glyph938-fail err))))

(defun glyph938-initial-presentation ()
  (let ((path (getenv "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE")))
    (when (and path (file-regular-p path))
      (condition-case nil
          (with-temp-buffer
            (insert-file-contents path)
            (let ((serial (read (current-buffer))))
              (and (integerp serial) (> serial 0))))
        (error nil)))))

(defun glyph938-await-native-frame ()
  ;; Wait only for startup publication, independent of glyph metrics or the
  ;; expected result. Errors and readiness timeouts remain fixture failures.
  (condition-case err
      (cond
       ((glyph938-initial-presentation) (glyph938-run))
       ((>= (float-time) glyph938-deadline)
        (error "No initial native presentation receipt"))
       (t (run-at-time 0.02 nil #'glyph938-await-native-frame)))
    (error (glyph938-fail err))))

(if (equal (getenv "NEOMACS_FONT_GLYPHS_NATIVE") "1")
    (progn
      (setq glyph938-deadline (+ (float-time) 20))
      (run-at-time 0 nil #'glyph938-await-native-frame))
  (run-at-time 0 nil #'glyph938-run))
