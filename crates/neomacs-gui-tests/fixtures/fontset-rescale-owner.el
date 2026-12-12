;;; fontset-rescale-owner.el --- #966 r4: who owns the opened size -*- lexical-binding: t; -*-

;; GNU `realize_default_face` gives the default face FRAME_FONT
;; (`src/xfaces.c:6025`), and `font_open_for_lface` multiplies a requested
;; size by `font_rescale_ratio` exactly once (`src/font.c:3424`). A realized
;; non-default face re-opens under the binding current when it is realized;
;; `clear-face-cache` makes it realize again (`src/xfaces.c:755-803`). The
;; binding itself is dynamically scoped, so a `let` around a font open is not
;; visible to a later open.

(require 'json)
(setq inhibit-startup-screen t initial-scratch-message nil create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(blink-cursor-mode -1)

(defun fsr-fdesc-px (f)
  (let ((info (and (fontp f) (font-info f))))
    (and info (aref info 2))))

(defun fsr-deffont ()
  (fsr-fdesc-px (face-attribute 'default :font)))

(defun fsr-buf (&rest parts)
  (switch-to-buffer (get-buffer-create "fsr"))
  (erase-buffer)
  (apply #'insert parts)
  (goto-char (point-min)))

(defun fsr-tagged (text tag face)
  (propertize text 'fsr-tag tag 'face face))

(defun fsr-at (tag)
  (with-current-buffer "fsr"
    (save-excursion
      (goto-char (point-min))
      (let ((m (text-property-search-forward 'fsr-tag tag t)))
        (if m (fsr-fdesc-px (font-at (prop-match-beginning m))) :json-false)))))

(defun fsr-at-begin ()
  (with-current-buffer "fsr"
    (fsr-fdesc-px (font-at (point-min)))))

(defun fsr-reset ()
  (setq face-font-rescale-alist nil)
  (clear-face-cache))

(defun fsr-row-i (state)
  ;; A frame font opened under a rule keeps that opened size: layout and
  ;; `font-at` must not scale FRAME_FONT again.
  (fsr-reset)
  (setq face-font-rescale-alist '(("DejaVu Sans Mono" . 1.5)))
  (set-frame-font "DejaVu Sans Mono-10" nil t)
  (fsr-buf "A\n")
  (redisplay t)
  (push (cons "i-deffont" (fsr-deffont)) state)
  (push (cons "i-at" (fsr-at-begin)) state)
  (push (cons "i-charh" (frame-char-height)) state)
  (set-fontset-font nil 'greek (font-spec :family "FreeSerif"))
  (redisplay t)
  (push (cons "i2-deffont" (fsr-deffont)) state)
  (push (cons "i2-at" (fsr-at-begin)) state)
  (push (cons "i2-charh" (frame-char-height)) state)
  state)

(defun fsr-row-e (state)
  ;; A set-fontset-font bumps the fontset revision; the default face still
  ;; owns FRAME_FONT, so it must not be rescaled.
  (fsr-reset)
  (set-frame-font "DejaVu Sans Mono-12" nil t)
  (fsr-buf "A" (fsr-tagged "α" "alpha" nil) "\n")
  (redisplay t)
  (push (cons "e0-at" (fsr-at-begin)) state)
  (push (cons "e0-charh" (frame-char-height)) state)
  (setq face-font-rescale-alist '(("DejaVu Sans Mono" . 1.5)))
  (set-fontset-font nil 'greek (font-spec :family "FreeSerif"))
  (redisplay t)
  (push (cons "e1-at" (fsr-at-begin)) state)
  (push (cons "e1-charh" (frame-char-height)) state)
  (push (cons "e1-alpha" (fsr-at "alpha")) state)
  (set-face-attribute 'default nil :foreground "red")
  (redisplay t)
  (push (cons "e2-at" (fsr-at-begin)) state)
  (push (cons "e2-charh" (frame-char-height)) state)
  (clear-face-cache)
  (redisplay t)
  (push (cons "e3-at" (fsr-at-begin)) state)
  (push (cons "e3-charh" (frame-char-height)) state)
  state)

(defun fsr-row-a (state)
  ;; A non-default face realizes under the rule; clear-face-cache realizes it
  ;; again; removing the rule and clearing returns it to the requested size.
  (fsr-reset)
  (set-frame-font "DejaVu Sans Mono-12" nil t)
  (fsr-buf (fsr-tagged "A" "serif" '(:family "FreeSerif")) "\n")
  (redisplay t)
  (push (cons "a0" (fsr-at "serif")) state)
  (setq face-font-rescale-alist '(("FreeSerif" . 1.5)))
  (clear-face-cache)
  (redisplay t)
  (push (cons "a1" (fsr-at "serif")) state)
  (with-current-buffer "fsr"
    (goto-char (point-max))
    (insert (fsr-tagged "B" "serif-red" '(:family "FreeSerif" :foreground "red"))))
  (redisplay t)
  (push (cons "a2a" (fsr-at "serif")) state)
  (push (cons "a2b" (fsr-at "serif-red")) state)
  (setq face-font-rescale-alist nil)
  (clear-face-cache)
  (redisplay t)
  (push (cons "a3a" (fsr-at "serif")) state)
  (push (cons "a3b" (fsr-at "serif-red")) state)
  state)

(defun fsr-row-a2 (state)
  ;; The rule exists before the first realization, then is removed.
  (fsr-reset)
  (set-frame-font "DejaVu Sans Mono-12" nil t)
  (setq face-font-rescale-alist '(("FreeSerif" . 1.5)))
  (fsr-buf (fsr-tagged "A" "serif" '(:family "FreeSerif")) "\n")
  (redisplay t)
  (push (cons "a2r0" (fsr-at "serif")) state)
  (setq face-font-rescale-alist nil)
  (clear-face-cache)
  (redisplay t)
  (push (cons "a2r1" (fsr-at "serif")) state)
  state)

(defun fsr-row-b (state)
  ;; The binding is dynamically scoped: a `let` around one open is not seen
  ;; by a later redisplay or set-frame-font.
  (fsr-reset)
  (set-frame-font "DejaVu Sans Mono-12" nil t)
  (fsr-buf (fsr-tagged "A" "serif" '(:family "FreeSerif" :foreground "blue")) "\n")
  (let ((face-font-rescale-alist '(("FreeSerif" . 2.0))))
    (push (cons "b0" (fsr-at "serif")) state))
  (redisplay t)
  (push (cons "b1" (fsr-at "serif")) state)
  (let ((face-font-rescale-alist '(("DejaVu Sans Mono" . 2.0))))
    (set-frame-font "DejaVu Sans Mono-10" nil t))
  (push (cons "b3-deffont" (fsr-deffont)) state)
  (push (cons "b3-charh" (frame-char-height)) state)
  (redisplay t)
  (push (cons "b4-deffont" (fsr-deffont)) state)
  (push (cons "b4-charh" (frame-char-height)) state)
  state)

(defun fsr-row-c (state)
  ;; A font-spec key keeps every slot font_match_p reads: :foundry rejects a
  ;; different foundry, :script needs an opened font object, and a nil entity
  ;; :adstyle slot does not reject.
  (fsr-reset)
  (set-frame-font "DejaVu Sans Mono-12" nil t)
  (setq face-font-rescale-alist
        (list (cons (font-spec :foundry "nosuchfoundry") 2.0)))
  (fsr-buf (fsr-tagged "A" "foundry" '(:family "FreeSerif")) "\n")
  (redisplay t)
  (push (cons "c0" (fsr-at "foundry")) state)
  (setq face-font-rescale-alist (list (cons (font-spec :script 'han) 2.0)))
  (with-current-buffer "fsr"
    (goto-char (point-max))
    (insert (fsr-tagged "B" "script" '(:family "DejaVu Sans"))))
  (redisplay t)
  (push (cons "c1" (fsr-at "script")) state)
  (setq face-font-rescale-alist
        (list (cons (font-spec :adstyle "nosuchstyle") 2.0)))
  (with-current-buffer "fsr"
    (goto-char (point-max))
    (insert (fsr-tagged "C" "adstyle" '(:family "DejaVu Sans Mono" :weight bold))))
  (redisplay t)
  (push (cons "c2" (fsr-at "adstyle")) state)
  state)

(defun fsr-row-j (state)
  ;; GNU multiplies an integer size by a Lisp double and truncates.
  (fsr-reset)
  (set-frame-font "DejaVu Sans Mono-12" nil t)
  (setq face-font-rescale-alist '(("FreeSerif" . 1.3)))
  (set-fontset-font nil 'greek (font-spec :family "FreeSerif" :size 10))
  (set-fontset-font nil 'cyrillic (font-spec :family "FreeSerif" :size 20))
  (fsr-buf (fsr-tagged "α" "alpha" nil) (fsr-tagged "Ж" "zhe" nil) "\n")
  (redisplay t)
  (push (cons "j-alpha" (fsr-at "alpha")) state)
  (push (cons "j-zhe" (fsr-at "zhe")) state)
  state)

(defun fsr-row-d (state)
  ;; A fontset name as the frame font: `set-frame-font' goes through
  ;; `set-face-attribute :font', where a string naming a fontset means its
  ;; ASCII font (`src/xfaces.c:3656-3661'). FRAME_FONTSET does not move and
  ;; the `font' frame parameter keeps the frame's font.
  (fsr-reset)
  (create-fontset-from-fontset-spec
   "-*-DejaVu Sans Mono-*-*-*-*-16-*-*-*-*-*-fontset-rv")
  (set-frame-font "fontset-rv" nil t)
  (push (cons "d-fontset" (face-attribute 'default :fontset)) state)
  (push (cons "d-fontparam" (frame-parameter nil 'font)) state)
  (push (cons "d-deffont" (fsr-deffont)) state)
  (set-fontset-font "fontset-rv" 'cyrillic (font-spec :family "FreeSerif" :size 11))
  (set-fontset-font nil 'greek (font-spec :family "FreeSerif" :size 9))
  (fsr-buf "A" (fsr-tagged "Ж" "zhe" nil) (fsr-tagged "α" "alpha" nil) "\n")
  (redisplay t)
  (push (cons "d-zhe" (fsr-at "zhe")) state)
  (push (cons "d-alpha" (fsr-at "alpha")) state)
  (push (cons "d-fontset2" (face-attribute 'default :fontset)) state)
  state)

(defun fsr-row-g (state)
  ;; `set-fontset-font' on the frame fontset's latin script is
  ;; `ascii_changed': GNU opens the spec on the default face, keeps
  ;; FRAME_FONTSET, and saves the opened XLFD in the `font' parameter.
  (fsr-reset)
  (set-frame-font "DejaVu Sans Mono-12" nil t)
  (push (cons "g0-fontset" (face-attribute 'default :fontset)) state)
  (set-fontset-font nil 'latin (font-spec :family "FreeSerif"))
  (push (cons "g-fontparam" (frame-parameter nil 'font)) state)
  (fsr-buf "A\n")
  (redisplay t)
  (push (cons "g-at" (fsr-at-begin)) state)
  (push (cons "g-deffont" (fsr-deffont)) state)
  (push (cons "g-fontset" (face-attribute 'default :fontset)) state)
  state)

(defun fsr-row-h (state)
  ;; `check_fontset_name' signals through `error', so the message carries
  ;; the effective text-quoting-style.
  (let ((err (condition-case e
                 (progn (set-fontset-font "Nonexistent Font-12" 'han "FreeSerif")
                        nil)
               (error e))))
    (push (cons "h-car" (format "%S" (car-safe err))) state)
    (push (cons "h-msg" (nth 1 err)) state))
  state)

(defun fsr-probe ()
  (condition-case err
      (let ((state nil))
        (setq state (fsr-row-d state))
        (setq state (fsr-row-i state))
        (setq state (fsr-row-e state))
        (setq state (fsr-row-a state))
        (setq state (fsr-row-a2 state))
        (setq state (fsr-row-b state))
        (setq state (fsr-row-c state))
        (setq state (fsr-row-j state))
        (setq state (fsr-row-g state))
        (setq state (fsr-row-h state))
        (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
          (insert (json-encode (cons (cons "passed" t) (nreverse state)))))
        (kill-emacs 0))
    (error
     (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
       (insert (json-encode `((passed . :json-false)
                              (error . ,(format "%S" err))))))
     (princ (format "fontset-rescale-owner failure: %S\n" err) 'external-debugging-output)
     (kill-emacs 1))))

(run-at-time 0.8 nil #'fsr-probe)
