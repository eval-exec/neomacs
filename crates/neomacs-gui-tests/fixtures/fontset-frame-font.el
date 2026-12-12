;;; fontset-frame-font.el --- frame fontset beats a sized default spec -*- lexical-binding: t -*-

;; GNU `fontset_from_font` puts the opened frame font, with only its
;; registry set, on the latin script and on the fontset fallback. A sized
;; `t` unicode spec therefore draws Greek at the spec size and Latin at the
;; face size. `set-fontset-font' with a nil fontset writes that frame
;; fontset, so Cyrillic beats the unicode spec. A fixnum :size 0 and a float
;; whose `POINT_TO_PIXEL` truncates to 0 open at 1 px (`font_open_entity`).

(require 'json)
(setq inhibit-startup-screen t initial-scratch-message nil create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(blink-cursor-mode -1)

(defun fontset-frame-write (value)
  (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
    (insert (json-encode value))))

(defun fontset-frame-px (font)
  (let ((info (and (fontp font) (font-info font))))
    (and info (aref info 2))))

(defun fontset-frame-family (font)
  (and (fontp font) (format "%s" (font-get font :family))))

(defun fontset-frame-probe ()
  (condition-case err
      (progn
        (set-frame-font "DejaVu Sans Mono-14" nil t)
        (set-fontset-font t 'unicode
                          (font-spec :family "DejaVu Sans Mono" :size 10))
        (set-fontset-font nil 'cyrillic
                          (font-spec :family "DejaVu Sans Mono" :size 11))
        ;; Split these two codepoints out of the unicode range after it is
        ;; installed. Both are Greek, so the frame fontset's latin entry
        ;; does not hide the zero size.
        (set-fontset-font t #x03b1
                          (font-spec :family "DejaVu Sans Mono" :size 0))
        (set-fontset-font t #x03b2
                          (font-spec :family "DejaVu Sans Mono" :size 0.3))
        (when (getenv "FONTSET_SIZE_SARASA")
          (set-fontset-font t #x30a2
                            (font-spec :family "Sarasa Mono SC" :size 0)))
        (switch-to-buffer (get-buffer-create "fontset-frame"))
        (erase-buffer)
        (insert (string ?A #x00e0 #x00e9 #x03a9 #x0416 #x03b1 #x03b2))
        (when (getenv "FONTSET_SIZE_SARASA")
          (insert (string #x30a2)))
        (goto-char (point-min))
        (redisplay)
        (let* ((at (point))
               (ascii (font-at at))
               (latin (font-at (1+ at)))
               (latin2 (font-at (+ 2 at)))
               (omega (font-at (+ 3 at)))
               (cyr (font-at (+ 4 at)))
               (alpha (font-at (+ 5 at)))
               (beta (font-at (+ 6 at)))
               (kana (and (getenv "FONTSET_SIZE_SARASA") (font-at (+ 7 at)))))
          (fontset-frame-write
           `((passed . t)
             (ascii-px . ,(fontset-frame-px ascii))
             (ascii-family . ,(fontset-frame-family ascii))
             (latin-px . ,(fontset-frame-px latin))
             (latin-family . ,(fontset-frame-family latin))
             (latin2-px . ,(fontset-frame-px latin2))
             (latin2-family . ,(fontset-frame-family latin2))
             (omega-px . ,(fontset-frame-px omega))
             (omega-family . ,(fontset-frame-family omega))
             (cyr-px . ,(fontset-frame-px cyr))
             (cyr-family . ,(fontset-frame-family cyr))
             (alpha-px . ,(fontset-frame-px alpha))
             (alpha-family . ,(fontset-frame-family alpha))
             (beta-px . ,(fontset-frame-px beta))
             (beta-family . ,(fontset-frame-family beta))
             (kana-px . ,(fontset-frame-px kana))
             (kana-family . ,(fontset-frame-family kana)))))
        (run-at-time 0.2 nil (lambda () (kill-emacs 0))))
    (error
     (fontset-frame-write `((passed . :json-false)
                            (error . ,(format "%S" err))))
     (princ (format "fontset-frame failure: %S\n" err) 'external-debugging-output)
     (kill-emacs 1))))

(run-at-time 0.8 nil #'fontset-frame-probe)
