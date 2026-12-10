;;; issue-964-fontset-reorder-oracle.el --- GH #964 GUI oracle fixture -*- lexical-binding: t; -*-

(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)

;; Pin English language environment so `charset-priority-list` starts with
;; `(ascii iso-8859-1 unicode ...)` regardless of `DisplaySession`'s `LC_ALL=C.UTF-8`
;; (under `UTF-8` language environment `unicode-bmp` is at index 0 so even GNU
;; gives `("fixed" . "iso10646-1")` score 0).
(set-language-environment "English")
(setq use-default-font-for-symbols nil)
(set-face-attribute 'default nil :family "DejaVu Sans Mono" :height 100)

(defvar issue964-wait-timer nil)
(defvar issue964-target-scale
  (let ((s (getenv "ISSUE964_WAIT_SCALE")))
    (and s (not (string-empty-p s)) (string-to-number s))))

(defun issue964-probe ()
  (let ((lines nil)
        (out (getenv "NEOMACS_COMMIT_RESULT_FILE"))
        (check-hidpi-fixed (equal (getenv "ISSUE964_CHECK_HIDPI_FIXED") "1")))
    (with-current-buffer (get-buffer-create "*repro*")
      (switch-to-buffer (current-buffer))
      (delete-other-windows)
      (erase-buffer)
      (insert "▶alpha\n"
              " beta\n")
      (goto-char 1)
      (redisplay t)
      (let* ((w (selected-window))
             (cw (frame-char-width))
             (ch (frame-char-height))
             (scale (and (fboundp 'frame-scale-factor) (frame-scale-factor)))
             (pw-tri (string-pixel-width "▶"))
             (pw-sp (string-pixel-width " "))
             (pos2 (pos-visible-in-window-p 2 w t))
             (pos9 (pos-visible-in-window-p 9 w t))
             (fontset-tri (seq-take (fontset-font (frame-parameter nil 'fontset) ?▶ t) 4))
             (f1 (font-at 1))
             (f1-name (and f1 (aref (font-info f1) 0)))
             (f1-family (and f1 (font-get f1 :family))))
        (push (format "ISSUE964 SCALE=%S" scale) lines)
        (push (format "ISSUE964 DEFAULT use-default=%S pw-eq=%S pos-aligned=%S cw-eq=%S"
                      use-default-font-for-symbols
                      (= pw-tri pw-sp)
                      (and (consp pos2) (consp pos9) (= (car pos2) (car pos9)))
                      (= pw-tri cw))
              lines)
        (push (format "ISSUE964 DEFAULT-METRICS cw=%S ch=%S pw-tri=%S pw-sp=%S pos2=%S pos9=%S"
                      cw ch pw-tri pw-sp pos2 pos9)
              lines)
        (push (format "ISSUE964 DEFAULT-FONTSET %S" fontset-tri) lines)
        (push (format "ISSUE964 DEFAULT-FONT-AT family=%S name=%S" f1-family f1-name) lines))

      ;; Explicit user override without :registry (`encoding = ascii`, rank 0)
      ;; must still beat `(nil . "iso10646-1")` in GNU `reorder_font_vector`.
      (set-fontset-font t ?▶ (font-spec :family "Fixed") nil 'prepend)
      (redisplay t)
      (let* ((f-fixed (font-at 1))
             (fi-fixed (and f-fixed (font-info f-fixed)))
             (fixed-pw (string-pixel-width "▶")))
        (push (format "ISSUE964 USER-OVERRIDE-FIXED family=%S size=%S pw=%S"
                      (and f-fixed (font-get f-fixed :family))
                      (and fi-fixed (aref fi-fixed 2))
                      fixed-pw)
              lines)
        (when check-hidpi-fixed
          ;; Part 2 (HiDPI `font-at` device_scale sync): at fractional scale
          ;; 1.75, `font-at` must open the exact same HiDPI bitmap strike that
          ;; layout measures (`10x20.pcf.gz`, 20px / 1.75 = 11px height,
          ;; 10px / 1.75 = 6px advance — NOT `7x13.pcf.gz` at scale 1.0 with
          ;; 13px height and 7px advance).
          (let* ((fi-size (and fi-fixed (aref fi-fixed 2)))
                 (fi-avg-width (and fi-fixed (aref fi-fixed 11)))
                 (fi-file (and fi-fixed (> (length fi-fixed) 12) (aref fi-fixed 12))))
            (push (format "ISSUE964 HIDPI-FIXED pw=%S size=%S avg-width=%S pw-matches-font-at=%S file=%S"
                          fixed-pw
                          fi-size
                          fi-avg-width
                          (and (integerp fixed-pw) (integerp fi-avg-width) (= fixed-pw fi-avg-width))
                          (and (stringp fi-file) (file-name-nondirectory fi-file)))
                  lines)))))

    (when (and out (not (string-empty-p out)))
      (with-temp-file out
        (dolist (line (nreverse lines))
          (insert line "\n"))
        (insert "ISSUE964-PASS\n"))))
  (kill-emacs 0))

(defun issue964-maybe-probe ()
  (when (or (null issue964-target-scale)
            (and (fboundp 'frame-scale-factor)
                 (< (abs (- (frame-scale-factor (selected-frame))
                            issue964-target-scale))
                    0.01)))
    (when issue964-wait-timer
      (cancel-timer issue964-wait-timer)
      (setq issue964-wait-timer nil))
    (issue964-probe)))

(setq issue964-wait-timer
      (run-at-time 0 0.02 #'issue964-maybe-probe))
