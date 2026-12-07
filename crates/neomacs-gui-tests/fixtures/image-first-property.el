;;; image-first-property.el --- First image property occurrence -*- lexical-binding: t; -*-
(require 'image)
(require 'json)
(setq inhibit-startup-screen t initial-scratch-message nil create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)
(setq-default mode-line-format nil header-line-format nil tab-line-format nil
              cursor-type nil)
(set-face-attribute 'default nil :family "DejaVu Sans Mono" :height 113
                    :foreground "#ffffff" :background "#000000")

(defconst image-first-svg
  "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"32\"/>")
(defconst image-first-paint-svg
  "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"32\"><rect width=\"100%\" height=\"100%\" fill=\"#ff00ff\"/></svg>")
(defvar image-first-state nil)
(defvar image-first-deadline 0)

(defun image-first-error (err)
  `((status . "error")
    (condition . ,(symbol-name (car err)))
    (data . ,(vconcat (mapcar #'prin1-to-string (cdr err))))))

(defun image-first-size (image)
  (condition-case err
      (let ((size (image-size image t)))
        `((status . "ok") (size . ,(vector (car size) (cdr size)))))
    (error (image-first-error err))))

(defun image-first-probe (case)
  (let ((name (nth 0 case)) (key (nth 1 case)) (properties (nth 2 case))
        (raw (eq (nth 3 case) 'raw)))
    (condition-case err
        (let ((image (if raw
                         (cons 'image (append (list :type 'svg :data image-first-svg)
                                              properties))
                       (apply #'create-image image-first-svg 'svg t properties))))
          `((name . ,name) (phase . "image-size")
            (property . ,(prin1-to-string (image-property image key)))
            (outcome . ,(image-first-size image))))
      (error
       `((name . ,name) (phase . "create-image")
         (outcome . ,(image-first-error err)))))))

(defun image-first-relative ()
  ;; Keep the exact row-F request while comparing each editor with its own
  ;; realized font controls. GNU X11 and Neo Wayland can have different DPI.
  (let* ((first (create-image image-first-svg 'svg t :height '(1.25 . em) :scale 1))
         (last (create-image image-first-svg 'svg t :height 10 :scale 1))
         (duplicate (create-image image-first-svg 'svg t
                                  :height '(1.25 . em) :height 10 :scale 1))
         (reversed (create-image image-first-svg 'svg t
                                 :height 10 :height '(1.25 . em) :scale 1)))
    `((first . ,(image-first-size first))
      (last . ,(image-first-size last))
      (duplicate . ,(image-first-size duplicate))
      (reversed . ,(image-first-size reversed))
      (duplicate-property . ,(prin1-to-string (image-property duplicate :height)))
      (reversed-property . ,(prin1-to-string (image-property reversed :height))))))

(defun image-first-retained-key (name first second)
  ;; Capture actual objects; a same-spelling newly interned symbol is not the
  ;; retained key used by GNU's C image implementation. Keep this destructive
  ;; probe after every ordinary image/control has already been constructed.
  (let* ((old-key (intern name))
         (removed (unintern name nil))
         (new-key (intern name))
         ;; In particular, do not put a :scale default before the tested keys.
         (base (list 'image :type 'svg :data image-first-svg))
         (probe
          (lambda (properties)
            (let ((image (append base properties)))
              `((outcome . ,(image-first-size image))
                (old-property . ,(prin1-to-string (image-property image old-key)))
                (new-property . ,(prin1-to-string (image-property image new-key))))))))
    `((removed . ,(if removed t :json-false))
      (same-key . ,(if (eq old-key new-key) t :json-false))
      (old-name . ,(symbol-name old-key))
      (new-name . ,(symbol-name new-key))
      (retained-old . ,(funcall probe (list old-key first)))
      (reinterned-new . ,(funcall probe (list new-key first)))
      (old-then-new . ,(funcall probe (list old-key first new-key second)))
      (new-then-old . ,(funcall probe (list new-key second old-key first))))))

(defun image-first-xpm-validation ()
  ;; Validation recognizes the property's spelling even when value lookup
  ;; would ignore the uninterned lookalike. Compare classification, not the
  ;; printed spelling of uninterned objects inside an error's image spec.
  (let* ((xpm "/* XPM */\nstatic char *image[] = {\n\"2 1 1 1\",\n\"a c #ff0000\",\n\"aa\"};\n")
         (base (list 'image :type 'xpm :data xpm))
         (lookalike (make-symbol ":color-symbols"))
         (classify
          (lambda (properties)
            (let ((outcome (image-first-size (append base properties))))
              (if (equal (cdr (assq 'status outcome)) "error")
                  `((status . "error")
                    (condition . ,(cdr (assq 'condition outcome))))
                outcome)))))
    `((control . ,(funcall classify (list :color-symbols nil)))
      (lookalike-duplicate . ,(funcall classify
                                       (list :color-symbols nil lookalike nil))))))

(defun image-first-validation-case (spec &optional predicate-only)
  ;; Keep predicate validity and the public sizing error separately visible.
  ;; A missing PNG file is still a valid descriptor; the positive file control
  ;; checks imagep alone and therefore does not depend on loading that file.
  (append `((imagep . ,(if (imagep spec) t :json-false)))
          (unless predicate-only `((size . ,(image-first-size spec))))))

(defun image-first-validation-rules ()
  ;; GNU valid_image_p looks up :type by EQ, while parse_image_spec recognizes
  ;; duplicate validation keys by name. Neither rule uses the same-name
  ;; uninterned object as the native type key.
  (let* ((lookalike-type (make-symbol ":type"))
         (lookalike-file (make-symbol ":file"))
         (png (list 'image :type 'png :file "__image_rule_missing_a.png")))
    `((svg-control . ,(image-first-validation-case
                      (list 'image :type 'svg :data image-first-svg :scale 1)))
      (uninterned-type . ,(image-first-validation-case
                          (list 'image lookalike-type 'svg
                                :data image-first-svg :scale 1)))
      (png-file-control . ,(image-first-validation-case png t))
      (png-duplicate-file . ,(image-first-validation-case
                             (append png (list :file "__image_rule_missing_b.png"))))
      (png-lookalike-duplicate-file
       . ,(image-first-validation-case
           (append png (list lookalike-file "__image_rule_missing_b.png")))))))

(defun image-first-write-state ()
  (let* ((path (getenv "NEOMACS_GUI_STATE_JSON"))
         (pending (concat path ".pending")))
    (with-temp-file pending (insert (json-encode image-first-state)))
    (rename-file pending path t)))

(defun image-first-read-serial (path)
  (when (and path (file-regular-p path))
    (condition-case nil
        (with-temp-buffer
          (insert-file-contents path)
          (let ((serial (read (current-buffer))))
            (and (integerp serial) (> serial 0) serial)))
      (error nil))))

(defun image-first-fail (err)
  (setq image-first-state `((failure . ,(prin1-to-string err))))
  (image-first-write-state)
  (kill-emacs 1))

(defun image-first-await-ack ()
  ;; The host acknowledges the first complete fresh PNG containing any image
  ;; ink, at ANY dimensions. It never waits for the dimensions being tested.
  (condition-case err
      (let ((serial (image-first-read-serial
                     (getenv "NEOMACS_IMAGE_FIRST_ACK_FILE")))
            (target (cdr (assq 'target-serial image-first-state))))
        (cond
         ((and serial (>= serial target))
          (push (cons 'observed-serial serial) image-first-state)
          (image-first-write-state)
          (kill-emacs 0))
         ((>= (float-time) image-first-deadline)
          (error "No fresh image-ink readback acknowledgement: target=%S" target))
         (t (run-at-time 0.02 nil #'image-first-await-ack))))
    (error (image-first-fail err))))

(defun image-first-run ()
  (condition-case err
      (let* ((cases
              '(("width-single" :width (:width 40 :scale 1))
                ("width-first" :width (:width 40 :width 12 :scale 1))
                ("width-reversed" :width (:width 12 :width 40 :scale 1))
                ("width-nil-first" :width (:width nil :width 12 :scale 1))
                ("width-string-first" :width (:width "bad" :width 12 :scale 1))
                ("width-invalid-second" :width (:width 40 :width "bad" :scale 1))
                ("width-absent" :width (:height 20 :scale 1))
                ("height-single" :height (:height 20 :scale 1))
                ("height-first" :height (:height 20 :height 6 :scale 1))
                ("height-reversed" :height (:height 6 :height 20 :scale 1))
                ("height-nil-first" :height (:height nil :height 6 :scale 1))
                ("height-string-first" :height (:height "bad" :height 6 :scale 1))
                ("height-negative-first" :height (:height -5 :height 6 :scale 1))
                ("height-float-first" :height (:height 10.5 :height 6 :scale 1))
                ("height-invalid-second" :height (:height 20 :height "bad" :scale 1))
                ("height-absent" :height (:width 40 :scale 1))
                ("max-width-first" :max-width (:max-width 40 :max-width 12 :scale 1))
                ("max-width-nil-first" :max-width (:max-width nil :max-width 12 :scale 1))
                ("max-height-first" :max-height (:max-height 20 :max-height 6 :scale 1))
                ("max-height-nil-first" :max-height (:max-height nil :max-height 6 :scale 1))
                ("scale-first" :scale (:scale 2 :scale 3 :scale 1))
                ("scale-reversed" :scale (:scale 3 :scale 2 :scale 1))
                ("scale-nil-first" :scale (:scale nil :scale 2))
                ("scale-string-first" :scale (:scale "bad" :scale 2))
                ("scale-invalid-second" :scale (:scale 1 :scale "bad"))
                ;; Raw specs bypass create-image's Lisp-side scale arithmetic.
                ("raw-scale-nil-first" :scale (:scale nil :scale 2) raw)
                ("raw-scale-string-first" :scale (:scale "bad" :scale 2) raw)
                ("raw-scale-nil-second" :scale (:scale 2 :scale nil) raw)
                ("raw-scale-string-second" :scale (:scale 2 :scale "bad") raw)))
             (info (font-info (face-font 'default)))
             ;; Querying this same numeric spec primes the ready decoder path.
             ;; Parsed size is part of the catalog request key, so an evaluator
             ;; fix cannot make the renderer's last-value request reuse it.
             (render-image (create-image image-first-paint-svg 'svg t
                                         :width 40 :width 12
                                         :height 20 :height 6 :scale 1))
             (render-size (image-size render-image t)))
        (unless (and (vectorp info) (> (aref info 2) 0))
          (error "DejaVu Sans Mono must realize a positive font size"))
        (let ((lookalike (make-symbol ":height")))
          (setq cases
                (append cases
                        (list
                         (list "raw-height-lookalike-first" :height
                               (list lookalike 20 :height 10 :scale 1) 'raw)
                         (list "raw-height-lookalike-last" :height
                               (list :height 10 lookalike 20 :scale 1) 'raw)))))
        (setq image-first-state
              `((cases . ,(vconcat (mapcar #'image-first-probe cases)))
                (relative . ,(image-first-relative))
                (font-pixels . ,(aref info 2))
                (render-size . ,(vector (car render-size) (cdr render-size)))
                (frame-size . ,(vector (frame-pixel-width) (frame-pixel-height)))))
        ;; These probes mutate the obarray. Run only after the normal matrix,
        ;; relative controls, and numeric render image have been evaluated.
        (push (cons 'validation (image-first-xpm-validation)) image-first-state)
        (push (cons 'validation-rules (image-first-validation-rules)) image-first-state)
        (push (cons 'retained-keys
                    `((height . ,(image-first-retained-key ":height" 10 20))
                      (scale . ,(image-first-retained-key ":scale" 2 3))))
              image-first-state)
        (switch-to-buffer (get-buffer-create "*image-first-property*"))
        (delete-other-windows)
        (erase-buffer)
        (setq-local cursor-type nil mode-line-format nil header-line-format nil)
        (insert-image render-image)
        (insert "\n")
        (goto-char (point-max))
        (redisplay t)
        (if (equal (getenv "NEOMACS_IMAGE_FIRST_NATIVE") "1")
            (let* ((debug (json-parse-string
                           (neomacs--frame-snapshot nil 'display-debug)
                           :object-type 'alist))
                   (target (cdr (assq 'last_interaction_presentation debug))))
              (unless (and (integerp target) (> target 0))
                (error "Final redisplay has no positive presentation ID: %S" target))
              (push (cons 'target-serial target) image-first-state)
              (image-first-write-state)
              (setq image-first-deadline (+ (float-time) 20))
              (run-at-time 0 nil #'image-first-await-ack))
          (let ((coding-system-for-write 'no-conversion))
            (with-temp-file (getenv "NEOMACS_DEBUG_SURFACE_READBACK_PNG")
              (set-buffer-multibyte nil)
              (insert (x-export-frames nil 'png))))
          (image-first-write-state)
          (kill-emacs 0)))
    (error (image-first-fail err))))

(defun image-first-await-native-frame ()
  ;; Native startup readiness is a positive published presentation receipt,
  ;; independent of any image property or expected image dimensions.
  (condition-case err
      (cond
       ((image-first-read-serial
         (getenv "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE"))
        (image-first-run))
       ((>= (float-time) image-first-deadline)
        (error "No initial native presentation receipt"))
       (t (run-at-time 0.02 nil #'image-first-await-native-frame)))
    (error (image-first-fail err))))

(if (equal (getenv "NEOMACS_IMAGE_FIRST_NATIVE") "1")
    (progn
      (setq image-first-deadline (+ (float-time) 20))
      (run-at-time 0 nil #'image-first-await-native-frame))
  (run-at-time 0 nil #'image-first-run))
