;;; fontset-charset-property-and-ascii-fallback-oracle.el --- GUI oracle fixture -*- lexical-binding: t; -*-

(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)

(defun followups--font-desc (f)
  (let* ((info (and f (font-info f)))
         (file (and info (> (length info) 12) (aref info 12))))
    (format "family=%S file=%S"
            (and f (font-get f :family))
            (and (stringp file) (file-name-nondirectory file)))))

(defun followups-probe ()
  (condition-case err
      (let ((lines nil)
            (out (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (with-current-buffer (get-buffer-create "*fontset-followups*")
      (switch-to-buffer (current-buffer))
      (delete-other-windows)

      ;; Part 1: Explicit `charset` text/overlay property forwarding and
      ;; `font-encoding-charset-alist` remapping (GNU src/fontset.c:984-1003,
      ;; 1050-1065).
      (set-language-environment "UTF-8")
      (set-face-attribute 'default nil :family "DejaVu Sans Mono" :weight 'regular :height 120)
      (set-fontset-font t ?Д (font-spec :registry "iso10646-1"))
      (set-fontset-font t ?Д
                        (font-spec :family "DejaVu Sans" :registry "iso8859-5")
                        nil 'append)

      (erase-buffer)
      (insert "Д")                                                      ; pos 1: plain
      (insert (propertize "Д" 'charset 'iso-8859-5))                    ; pos 2: direct charset
      (insert (propertize "Д" 'charset 'cyrillic-iso8859-5))            ; pos 3: alist-mapped
      (insert "Д")                                                      ; pos 4: overlay
      (let ((ov-low (make-overlay 4 5))
            (ov-high (make-overlay 4 5)))
        (overlay-put ov-low 'charset 'utf-8)
        (overlay-put ov-low 'priority 1)
        (overlay-put ov-high 'charset 'iso-8859-5)
        (overlay-put ov-high 'priority 10))
      (insert (propertize "Д" 'charset 'not-a-valid-charset))           ; pos 5: invalid charset
      (insert "Д")                                                      ; pos 6: cons-priority overlay
      (let ((ov-int (make-overlay 6 7))
            (ov-cons (make-overlay 6 7)))
        (overlay-put ov-int 'charset 'utf-8)
        (overlay-put ov-int 'priority 10)
        (overlay-put ov-cons 'charset 'iso-8859-5)
        (overlay-put ov-cons 'priority '(20 . 0)))
      (put 'followups-iso5-cat 'charset 'iso-8859-5)
      (insert (propertize "Д" 'category 'followups-iso5-cat))           ; pos 7: category text prop
      (insert "Д")                                                      ; pos 8: category overlay
      (let ((ov-cat (make-overlay 8 9)))
        (overlay-put ov-cat 'category 'followups-iso5-cat))
      (goto-char (point-min))
      (redisplay t)

      (dolist (case '((1 . "BUF-PLAIN")
                      (2 . "BUF-ISO8859-5")
                      (3 . "BUF-ALIST-MAP")
                      (4 . "BUF-OVERLAY")
                      (5 . "BUF-INVALID")
                      (6 . "BUF-CONS-PRIO-OVERLAY")
                      (7 . "BUF-CAT-TEXTPROP")
                      (8 . "BUF-CAT-OVERLAY")))
        (let ((pos (car case))
              (label (cdr case)))
          (push (format "CHARSET %s font-at=[%s] internal=[%s]"
                        label
                        (followups--font-desc (font-at pos))
                        (followups--font-desc (car-safe (internal-char-font pos ?Д))))
                lines)))

      (let ((s-plain "Д")
            (s-iso (propertize "Д" 'charset 'iso-8859-5))
            (s-alist (propertize "Д" 'charset 'cyrillic-iso8859-5))
            (s-cat (propertize "Д" 'category 'followups-iso5-cat))
            (s-invalid (propertize "Д" 'charset 'not-a-valid-charset)))
        (push (format "CHARSET STR-PLAIN font-at=[%s]"
                      (followups--font-desc (font-at 0 nil s-plain)))
              lines)
        (push (format "CHARSET STR-ISO8859-5 font-at=[%s]"
                      (followups--font-desc (font-at 0 nil s-iso)))
              lines)
        (push (format "CHARSET STR-ALIST-MAP font-at=[%s]"
                      (followups--font-desc (font-at 0 nil s-alist)))
              lines)
        (push (format "CHARSET STR-CAT font-at=[%s]"
                      (followups--font-desc (font-at 0 nil s-cat)))
              lines)
        (push (format "CHARSET STR-INVALID font-at=[%s]"
                      (followups--font-desc (font-at 0 nil s-invalid)))
              lines))

      ;; Part 2: Unavailable-family ASCII face realization prefers
      ;; `DEFAULT_ENCODING` (iso8859-1) before unconstrained `ascii-0` within
      ;; each `(family, foundry)` pair (GNU src/font.c:3230-3236, 3347-3376),
      ;; skipping non-Latin1 fonts such as Noto Sans Arabic under shared
      ;; foundry `GOOG`.
      (defface followups-goog-fallback
        '((t :family "NoSuchFamily" :foundry "GOOG" :weight regular :height 120))
        "Face requesting a missing family under foundry GOOG.")
      (dolist (lang '("UTF-8" "Russian"))
        (set-language-environment lang)
        (erase-buffer)
        (insert (propertize "D Д\n" 'face 'followups-goog-fallback))
        (goto-char (point-min))
        (redisplay t)
        (push (format "ASCII-FALLBACK LANG=%s face-font=%S lat=[%s] cyr=[%s]"
                      lang
                      (face-font 'followups-goog-fallback)
                      (followups--font-desc (font-at 1))
                      (followups--font-desc (font-at 3)))
              lines))

      ;; Part 3: Live redisplay `charset` property splitting on the same logical
      ;; face (`default`), verified via live glyph-matrix geometry
      ;; (`window-text-pixel-size` / `line-pixel-height`) with a distinct-size
      ;; `iso8859-5` fontset entry (GNU src/xdisp.c:8714-8733, src/fontset.c:984-1030).
      (set-language-environment "UTF-8")
      (set-face-attribute 'default nil :family "DejaVu Sans Mono" :weight 'regular :height 120)
      (set-fontset-font t ?Д (font-spec :registry "iso10646-1"))
      (set-fontset-font t ?Д
                        (font-spec :family "DejaVu Sans" :registry "iso8859-5" :size 28)
                        nil 'append)
      (put 'followups-iso5-cat 'charset 'iso-8859-5)
      (erase-buffer)
      (let* ((spans nil)
             (add-line
             (lambda (label builder)
               (let ((beg (point)))
                 (funcall builder)
                 (let ((end (point)))
                   (insert "\n")
                   (push (list label beg end) spans))))))
        (funcall add-line "PLAIN" (lambda () (insert "Д")))
        (funcall add-line "MIXED-TEXTPROP"
                 (lambda () (insert "Д" (propertize "Д" 'charset 'iso-8859-5))))
        (funcall add-line "MIXED-ALIST"
                 (lambda () (insert "Д" (propertize "Д" 'charset 'cyrillic-iso8859-5))))
        (funcall add-line "MIXED-OVERLAY"
                 (lambda ()
                   (insert "Д")
                   (let ((p (point)))
                     (insert "Д")
                     (overlay-put (make-overlay p (point)) 'charset 'iso-8859-5))))
        (funcall add-line "MIXED-CATEGORY"
                 (lambda () (insert "Д" (propertize "Д" 'category 'followups-iso5-cat))))
        (funcall add-line "BEFORE-STRING-CHARSET"
                 (lambda ()
                   (let ((p (point)))
                     (insert "Д")
                     (overlay-put (make-overlay p (point)) 'before-string
                                  (propertize "Д" 'charset 'iso-8859-5)))))
        (funcall add-line "PLAIN-DISPLAY-ON-CHARSET-ANCHOR"
                 (lambda ()
                   (insert (propertize "x" 'charset 'iso-8859-5 'display "Д"))))
        (funcall add-line "CHARSET-DISPLAY-ON-PLAIN-ANCHOR"
                 (lambda ()
                   (insert (propertize "y" 'display (propertize "Д" 'charset 'iso-8859-5)))))
        (goto-char (point-min))
        (redisplay t)
        (dolist (spec (nreverse spans))
          (let* ((label (nth 0 spec))
                 (beg (nth 1 spec))
                 (end (nth 2 spec))
                 (sz (window-text-pixel-size nil beg end)))
            (push (format "REDISPLAY-CHARSET %s size=%S" label sz) lines)))))

    ;; Part 4: Indirect text properties on Lisp strings (`category`,
    ;; `char-property-alias-alist`, `default-text-properties`, and explicit
    ;; direct `nil` shadowing) in overlay before-string and `display` strings.
    (put 'followups-str-face-cat 'face '(:height 240))
    (let ((buf (get-buffer-create "*followups-str-indirect*")))
      (set-window-buffer (selected-window) buf)
      (with-current-buffer buf
        (let ((probe-case
               (lambda (label setup-fn)
                 (remove-overlays)
                 (erase-buffer)
                 (setq-local char-property-alias-alist nil)
                 (setq-local default-text-properties nil)
                 (funcall setup-fn)
                 (goto-char (point-min))
                 (redisplay t)
                 (push (format "REDISPLAY-STR-INDIRECT %s size=%S"
                               label
                               (window-text-pixel-size nil 1 2))
                       lines))))
          (funcall probe-case "BEFORE-STR-CAT-CHARSET"
                   (lambda ()
                     (insert "Д\n")
                     (overlay-put (make-overlay 1 2) 'before-string
                                  (propertize "Д" 'category 'followups-iso5-cat))))
          (funcall probe-case "DISPLAY-STR-CAT-CHARSET"
                   (lambda ()
                     (insert "Д\n")
                     (put-text-property 1 2 'display
                                        (propertize "Д" 'category 'followups-iso5-cat))))
          (funcall probe-case "DISPLAY-STR-ALIAS-CHARSET"
                   (lambda ()
                     (insert "Д\n")
                     (setq-local char-property-alias-alist '((charset my-str-cs)))
                     (put-text-property 1 2 'display
                                        (propertize "Д" 'my-str-cs 'iso-8859-5))))
          (funcall probe-case "DISPLAY-STR-DEFAULT-ON-PLAIN"
                   (lambda ()
                     (insert "Д\n")
                     (setq-local default-text-properties '(charset iso-8859-5))
                     (put-text-property 1 2 'display "Д")))
          (funcall probe-case "DISPLAY-STR-NIL-OVERRIDES-DEFAULT"
                   (lambda ()
                     (insert "Д\n")
                     (setq-local default-text-properties '(charset iso-8859-5))
                     (put-text-property 1 2 'display (propertize "Д" 'charset nil))))
          (funcall probe-case "DISPLAY-STR-CAT-FACE"
                   (lambda ()
                     (insert "A\n")
                     (put-text-property 1 2 'display
                                        (propertize "A" 'category 'followups-str-face-cat))))
          (funcall probe-case "DISPLAY-STR-ALIAS-FACE"
                   (lambda ()
                     (insert "A\n")
                     (setq-local char-property-alias-alist '((face my-str-face)))
                     (put-text-property 1 2 'display
                                        (propertize "A" 'my-str-face '(:height 240))))))))

    (when (and out (not (string-empty-p out)))
      (with-temp-file out
        (dolist (line (nreverse lines))
          (insert line "\n"))
        (insert "FOLLOWUPS-PASS\n"))))
    (error
     (princ (format "FOLLOWUPS-ERROR: %S\n" err) #'external-debugging-output)
     (kill-emacs 1)))
  (kill-emacs 0))

(run-at-time 0 nil #'followups-probe)
