;;; face-geometry-x11.el --- Frame and text geometry for non-default faces -*- lexical-binding: t; -*-

;; GNU 31.1 contract, pinned commit a360712c9d:
;;
;; `frame-char-height' (src/frame.c `Fframe_char_height') returns
;; `FRAME_LINE_HEIGHT' for a window-system frame. `x_new_font'
;; (src/xterm.c) sets that from `get_font_ascent_descent' of the frame's
;; default font, which is `FONT_BASE + FONT_DESCENT' unless the font is
;; `FONT_TOO_HIGH' (src/xdisp.c `normal_char_ascent_descent'). A face on
;; buffer text does not change it. Changing the default face's font does,
;; including a proportional family and a bold weight.
;;
;; `window-text-pixel-size' (src/xdisp.c `window_text_pixel_size') walks
;; the display iterator from FROM to TO and returns the pixel width and
;; height of that text, so a `variable-pitch' or `bold' face contributes
;; its own glyph metrics.
;;
;; `font-info' HEIGHT is ascent + descent (src/font.c `Ffont_info').
;;
;; The harness points FONTCONFIG_FILE at the pinned DejaVu and Ubuntu
;; faces. This file asks for DejaVu Sans and DejaVu Sans Mono at pixel
;; size 16 (`font-spec' :size is pixels). It writes one JSON object to
;; NEOMACS_GUI_STATE_JSON:
;;
;;   {"rows":[ ROW ... ]}
;;
;; ROW keys: label, char-height, char-width, text-width, text-height,
;; font-size, font-height, font-ascent, font-descent, font-space,
;; font-average, family, weight, file.
;;
;; Rows, in order:
;;   default-mono            default face is DejaVu Sans Mono 16
;;   default-variable        default face is DejaVu Sans 16
;;   default-bold            default face is DejaVu Sans Mono 16 bold
;;   text-variable-pitch     default is mono again; the measured text
;;                           wears the variable-pitch face (DejaVu Sans 16)
;;   text-bold               same default; the measured text wears bold

(require 'json)

(setq inhibit-startup-screen t
      create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)

(defvar neo-fg-mono
  (font-spec :family "DejaVu Sans Mono" :size 16 :weight 'normal :slant 'normal))
(defvar neo-fg-sans
  (font-spec :family "DejaVu Sans" :size 16 :weight 'normal :slant 'normal))
(defvar neo-fg-bold
  (font-spec :family "DejaVu Sans Mono" :size 16 :weight 'bold :slant 'normal))

(defun neo-fg-note (step)
  "Publish STEP on stderr. A hung editor's last line names the stall."
  (princ (format "FACE-GEOMETRY-STATE %s\n" step) 'external-debugging-output))

(defun neo-fg-emit (object)
  "Write OBJECT as one JSON line to NEOMACS_GUI_STATE_JSON."
  (let ((path (getenv "NEOMACS_GUI_STATE_JSON")))
    (unless path (error "NEOMACS_GUI_STATE_JSON is unset"))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat (json-encode object) "\n") nil path nil 'silent))))

(defun neo-fg-name (value)
  "Render a face attribute VALUE as a string."
  (cond ((symbolp value) (symbol-name value))
        ((stringp value) value)
        (t (format "%S" value))))

(defun neo-fg-row (label from to)
  "One geometry record for the text between FROM and TO."
  (redisplay t)
  (let* ((font (font-at from))
         (info (and font (font-info font)))
         (size (window-text-pixel-size nil from to t))
         (file (and info (aref info 12))))
    `((label . ,label)
      (char-height . ,(frame-char-height))
      (char-width . ,(frame-char-width))
      (text-width . ,(car size))
      (text-height . ,(cdr size))
      (font-size . ,(and info (aref info 2)))
      (font-height . ,(and info (aref info 3)))
      (font-ascent . ,(and info (aref info 8)))
      (font-descent . ,(and info (aref info 9)))
      (font-space . ,(and info (aref info 10)))
      (font-average . ,(and info (aref info 11)))
      (family . ,(and font (neo-fg-name (font-get font :family))))
      (weight . ,(and font (neo-fg-name (font-get font :weight))))
      (file . ,(and (stringp file) (file-name-nondirectory file))))))

(defun neo-fg-fill (text)
  "Replace the buffer with TEXT and return the start and end positions."
  (erase-buffer)
  (insert text)
  (cons (point-min) (+ (point-min) (length text))))

(defun neo-fg-run ()
  "Record the five face-geometry rows and exit."
  (neo-fg-note "run")
  (switch-to-buffer (get-buffer-create "*face-geometry*"))
  (setq-local line-spacing nil
              mode-line-format nil
              header-line-format nil
              truncate-lines t)
  (let (rows bounds)
    (neo-fg-note "default-mono")
    (set-face-attribute 'default nil :font neo-fg-mono)
    (setq bounds (neo-fg-fill "MHWmw"))
    (push (neo-fg-row "default-mono" (car bounds) (cdr bounds)) rows)

    (neo-fg-note "default-variable")
    (set-face-attribute 'default nil :font neo-fg-sans)
    (setq bounds (neo-fg-fill "MHWmw"))
    (push (neo-fg-row "default-variable" (car bounds) (cdr bounds)) rows)

    (neo-fg-note "default-bold")
    (set-face-attribute 'default nil :font neo-fg-bold)
    (setq bounds (neo-fg-fill "MHWmw"))
    (push (neo-fg-row "default-bold" (car bounds) (cdr bounds)) rows)

    (neo-fg-note "text-faces")
    (set-face-attribute 'default nil :font neo-fg-mono)
    (set-face-attribute 'variable-pitch nil :font neo-fg-sans)
    (erase-buffer)
    (insert (propertize "MHWmw" 'face 'variable-pitch) "\n"
            (propertize "MHWmw" 'face 'bold))
    (push (neo-fg-row "text-variable-pitch" 1 6) rows)
    (push (neo-fg-row "text-bold" 7 12) rows)

    ;; A vector, so `json-encode' emits an array rather than mistaking the
    ;; list of alists for one object.
    (neo-fg-note "emit")
    (neo-fg-emit `((rows . ,(vconcat (nreverse rows)))))
    (neo-fg-note "done")
    (kill-emacs 0)))

(defun neo-fg-fail (err)
  "Record ERR and exit nonzero."
  (ignore-errors
    (neo-fg-emit `((error . ,(format "%S" err)))))
  (kill-emacs 1))

;; Schedule after the first frame exists. Doing the face change while this
;; file is still loading never reaches `kill-emacs' on the X11 oracle.
(condition-case err
    (run-at-time 0.5 nil
                 (lambda ()
                   (condition-case inner
                       (neo-fg-run)
                     (error (neo-fg-fail inner)))))
  (error (neo-fg-fail err)))
