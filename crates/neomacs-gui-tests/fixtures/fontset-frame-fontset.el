;;; fontset-frame-fontset.el --- the frame fontset created, named and listed as GNU does -*- lexical-binding: t; -*-

;; GNU `fontset_from_font` (`src/fontset.c`) names an automatic fontset
;; `Ffont_xlfd_name` of the frame font's spec with the alias in place of its
;; registry, and `x_new_font` runs it as soon as `set-frame-font` installs the
;; font: `gui_set_font` ends in `recompute_basic_faces`, so the default face's
;; `:fontset` answers before any redisplay. `fontset-name-p` answers through
;; `fontset-alias-alist`, and `Ffontset_list` walks the id table, whose order
;; depends on recycled ids, so the rows compare fontset-list as a set.
;;
;; `Fset_fontset_font` turns a font name string into `Ffont_spec (:name ...)`,
;; so "Family:pixelsize=13" and "Family-9" carry sizes. `font_open_for_lface`
;; multiplies the open size by `font_rescale_ratio`: the first
;; `face-font-rescale-alist` entry whose regexp matches the entity's XLFD, or
;; whose font-spec matches the entity.
;;
;; Rows are facts both engines report; Neomacs must equal GNU on each.

(require 'json)
(setq inhibit-startup-screen t initial-scratch-message nil create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(blink-cursor-mode -1)
(setq cursor-type nil)

(defun fontset-fs-write (value)
  (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
    (insert (json-encode value))))

(defun fontset-fs-px (font)
  (let ((info (and (fontp font) (font-info font))))
    (and info (aref info 2))))

(defun fontset-fs-at (char)
  (save-excursion
    (goto-char (point-min))
    (search-forward (string char))
    (font-at (1- (point)))))

(defun fontset-fs-mask (name)
  ;; The face size follows the display's resolution, which the two engines
  ;; read one pixel apart on Xvfb. Only the startup name carries it.
  (and name (replace-regexp-in-string "-[0-9]+-" "-<px>-" name)))

(defun fontset-fs-autos ()
  ;; GNU `Ffontset_list` walks `Vfontset_table` by id and conses, so the id
  ;; allocation (with recycled slots) decides the order; probe sessions have
  ;; seen both. The set of names is what the contract fixes.
  (sort (mapcar #'fontset-fs-mask
                (seq-filter (lambda (name)
                              (string-match-p "fontset-\\(auto[0-9]*\\|startup\\)\\'" name))
                            (fontset-list)))
        #'string<))

(defun fontset-fs-family (font)
  (and (fontp font) (format "%s" (font-get font :family))))

(defun fontset-fs-sizes ()
  `((face-px . ,(fontset-fs-px (font-at (point-min))))
    (alpha-px . ,(fontset-fs-px (fontset-fs-at #x03b1)))
    (zhe-px . ,(fontset-fs-px (fontset-fs-at #x0416)))
    (alpha-family . ,(fontset-fs-family (fontset-fs-at #x03b1)))
    (zhe-family . ,(fontset-fs-family (fontset-fs-at #x0416)))))

(defun fontset-fs-probe ()
  (condition-case err
      (progn
        (switch-to-buffer (get-buffer-create "fontset-fs"))
        (erase-buffer)
        ;; Latin, Greek and Cyrillic, the scripts DejaVu Sans Mono covers.
        (insert (string ?A #x00e0 #x00e9 #x03a9 #x0416 #x03b1 #x03b2))
        (goto-char (point-min))
        (redisplay t)
        ;; `setq' on `face-font-rescale-alist' mutates the default value, so
        ;; the saved copy must be taken before the F4 sections change it.
        (let ((saved-rescale (default-value 'face-font-rescale-alist))
              (state `((passed . t)
                       (rescale-default . ,(format "%S" (default-value 'face-font-rescale-alist)))
                       (startup-namep . ,(if (fontset-name-p "fontset-startup") t :json-false))
                       (startup-face . ,(face-attribute 'default :fontset))
                       (startup-query-alias . ,(query-fontset "fontset-startup"))
                       (startup-query-font . ,(query-fontset (frame-parameter nil 'font))))))
          ;; N1: the fontset exists as soon as the frame font is installed.
          (set-frame-font "DejaVu Sans Mono-12" nil t)
          (push (cons "q1-face" (face-attribute 'default :fontset)) state)
          (push (cons "q1-query-font" (query-fontset (frame-parameter nil 'font))) state)
          (redisplay t)
          (push (cons "q2-face" (face-attribute 'default :fontset)) state)
          (set-frame-font "DejaVu Sans Mono-14" nil t)
          (push (cons "q3-face" (face-attribute 'default :fontset)) state)
          (set-frame-font "DejaVu Sans Mono-12" nil t)
          (push (cons "q4-face" (face-attribute 'default :fontset)) state)
          (push (cons "autos" (fontset-fs-autos)) state)
          ;; `rassoc` returns the `(NAME . ALIAS)` pair; its cdr is a string,
          ;; so `length` on that dotted pair is a type error. Count presence.
          (push (cons "startup-alias-entries"
                      (if (rassoc "fontset-startup" fontset-alias-alist) 1 0))
                state)
          ;; F3: font name strings go through the font-name parser.
          (set-fontset-font nil 'greek "DejaVu Sans Mono:pixelsize=13")
          (set-fontset-font nil #x0416 "DejaVu Sans Mono-9")
          (redisplay t)
          (push (cons "f3" (fontset-fs-sizes)) state)
          ;; F4: a regexp rule rescales every DejaVu entity.
          (setq face-font-rescale-alist '(("DejaVu Sans Mono" . 1.5) ("-cdac$" . 1.3)))
          (clear-face-cache)
          (redisplay t)
          (push (cons "f4-regexp" (fontset-fs-sizes)) state)
          ;; F4: a font-spec rule.
          (setq face-font-rescale-alist
                (list (cons (font-spec :family "DejaVu Sans Mono") 1.25)))
          (clear-face-cache)
          (redisplay t)
          (push (cons "f4-spec" (fontset-fs-sizes)) state)
          ;; F4: restoring the saved alist opens the entries at their own
          ;; sizes again; the default face keeps the frame's opened font.
          (setq face-font-rescale-alist saved-rescale)
          (clear-face-cache)
          (redisplay t)
          (push (cons "f4-default" (fontset-fs-sizes)) state)
          (fontset-fs-write (nreverse state)))
        (run-at-time 0.2 nil (lambda () (kill-emacs 0))))
    (error
     (fontset-fs-write `((passed . :json-false)
                         (error . ,(format "%S" err))))
     (princ (format "fontset-frame-fontset failure: %S\n" err) 'external-debugging-output)
     (kill-emacs 1))))

(run-at-time 0.8 nil #'fontset-fs-probe)
