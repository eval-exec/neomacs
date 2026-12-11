;;; fontset-spec-size.el --- set-fontset-font :size opens that font -*- lexical-binding: t -*-

;; The frame face is DejaVu Sans Mono-14. A fontset entry's :size must be
;; the size font-info reports for a character that entry covers. An integer
;; is pixels. A float is points, converted by the frame's resolution.

(require 'json)
(setq inhibit-startup-screen t initial-scratch-message nil create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(blink-cursor-mode -1)

(defun fontset-size-write (value)
  (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
    (insert (json-encode value))))

(defun fontset-size-px (font)
  (let ((info (and (fontp font) (font-info font))))
    (and info (aref info 2))))

(defun fontset-size-family (font)
  (and (fontp font) (format "%s" (font-get font :family))))

(defun fontset-size-probe ()
  (condition-case err
      (progn
        (set-frame-font "DejaVu Sans Mono-14" nil t)
        (set-fontset-font t '(#x03b1 . #x03c9)
                          (font-spec :family "DejaVu Sans Mono" :size 9))
        ;; U+0394 is Greek, outside the frame fontset `fontset_from_font`
        ;; installs for the latin script. A latin character would keep the
        ;; face size even with :size set on fontset-default.
        (set-fontset-font t #x0394
                          (font-spec :family "DejaVu Sans Mono" :size 9.0))
        (when (getenv "FONTSET_SIZE_SARASA")
          (set-fontset-font t '(#x4e00 . #x9fff)
                            (font-spec :family "Sarasa Mono SC" :size 9))
          (set-fontset-font t '(#x3042 . #x3042)
                            (font-spec :family "Sarasa Mono SC" :size 9.0)))
        (switch-to-buffer (get-buffer-create "fontset-size"))
        (erase-buffer)
        (insert (string ?A #x03b1 #x0394))
        (when (getenv "FONTSET_SIZE_SARASA")
          (insert (string #x4e00 #x3042)))
        (goto-char (point-min))
        (redisplay)
        (let* ((ascii (font-at (point)))
               (greek (font-at (1+ (point))))
               (delta (font-at (+ 2 (point))))
               (han (and (getenv "FONTSET_SIZE_SARASA") (font-at (+ 3 (point)))))
               (kana (and (getenv "FONTSET_SIZE_SARASA") (font-at (+ 4 (point))))))
          (fontset-size-write
           `((passed . t)
             (ascii-px . ,(fontset-size-px ascii))
             (ascii-family . ,(fontset-size-family ascii))
             (greek-px . ,(fontset-size-px greek))
             (greek-family . ,(fontset-size-family greek))
             (delta-px . ,(fontset-size-px delta))
             (delta-family . ,(fontset-size-family delta))
             (han-px . ,(fontset-size-px han))
             (han-family . ,(fontset-size-family han))
             (kana-px . ,(fontset-size-px kana))
             (kana-family . ,(fontset-size-family kana)))))
        (run-at-time 0.2 nil (lambda () (kill-emacs 0))))
    (error
     (fontset-size-write `((passed . :json-false)
                           (error . ,(format "%S" err))))
     (princ (format "fontset-size failure: %S\n" err) 'external-debugging-output)
     (kill-emacs 1))))

(run-at-time 0.8 nil #'fontset-size-probe)
