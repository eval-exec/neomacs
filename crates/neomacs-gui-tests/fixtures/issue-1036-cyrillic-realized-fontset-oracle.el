;;; issue-1036-cyrillic-realized-fontset-oracle.el --- GH #1036 GUI oracle fixture -*- lexical-binding: t; -*-

(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)

(defface issue1036-heading
  '((t :family "Ubuntu" :height 140))
  "Custom non-default face with explicit family (like org-level-1 in #1036).")

(defun issue1036--font-desc (pos)
  (let* ((f (font-at pos))
         (info (and f (font-info f)))
         (file (and info (> (length info) 12) (aref info 12))))
    (format "family=%S file=%S"
            (and f (font-get f :family))
            (and (stringp file) (file-name-nondirectory file)))))

(defun issue1036-probe ()
  (let ((lines nil)
        (out (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (with-current-buffer (get-buffer-create "*issue-1036*")
      (switch-to-buffer (current-buffer))
      (delete-other-windows)

      ;; Scenario 1: Default face ("DejaVu Sans Mono") + custom face ("Ubuntu")
      ;; across all 6 locales, including Cyrillic-ISO and Bulgarian where
      ;; `charset-priority-list` prioritizes legacy Cyrillic charsets.
      ;; Also append explicit legacy iso8859-5 / microsoft-cp1251 entries
      ;; targeting "DejaVu Sans" so any bogus `CHAR_CHARSET` repertory
      ;; promotion (Bug A) would immediately hijack Cyrillic away from the
      ;; face's own family.
      (set-fontset-font t 'cyrillic
                        (font-spec :family "DejaVu Sans" :registry "iso8859-5")
                        nil 'append)
      (set-fontset-font t 'cyrillic
                        (font-spec :family "DejaVu Sans" :registry "microsoft-cp1251")
                        nil 'append)
      (set-face-attribute 'default nil :family "Ubuntu Mono" :weight 'regular :height 120)

      (dolist (lang '("UTF-8" "English" "Russian" "Cyrillic-ISO" "Cyrillic-KOI8" "Bulgarian"))
        (set-language-environment lang)
        (erase-buffer)
        (insert "D Д\n")
        (let ((start (point)))
          (insert "H Привет Д\n")
          (put-text-property start (1- (point)) 'face 'issue1036-heading))
        (goto-char (point-min))
        (redisplay t)
        (let ((def-lat (issue1036--font-desc 1))
              (def-cyr (issue1036--font-desc 3))
              (hd-lat (issue1036--font-desc 5))
              (hd-cyr (issue1036--font-desc 7)))
          (push (format "ISSUE1036 LANG=%s DEFAULT lat=[%s] cyr=[%s] same=%S"
                        lang def-lat def-cyr (equal def-lat def-cyr))
                lines)
          (push (format "ISSUE1036 LANG=%s HEADING lat=[%s] cyr=[%s] same=%S"
                        lang hd-lat hd-cyr (equal hd-lat hd-cyr))
                lines)))

      ;; Scenario 2: Explicit prepend override to "DejaVu Sans" must still take
      ;; precedence over the ASCII-matched face family for Cyrillic only.
      (set-language-environment "UTF-8")
      (set-fontset-font t 'cyrillic
                        (font-spec :family "DejaVu Sans" :registry "iso10646-1")
                        nil 'prepend)
      (erase-buffer)
      (insert "D Д\n")
      (goto-char (point-min))
      (redisplay t)
      (push (format "ISSUE1036 OVERRIDE lat=[%s] cyr=[%s]"
                    (issue1036--font-desc 1)
                    (issue1036--font-desc 3))
            lines))

    (when (and out (not (string-empty-p out)))
      (with-temp-file out
        (dolist (line (nreverse lines))
          (insert line "\n"))
        (insert "ISSUE1036-PASS\n"))))
  (kill-emacs 0))

(run-at-time 0 nil #'issue1036-probe)
