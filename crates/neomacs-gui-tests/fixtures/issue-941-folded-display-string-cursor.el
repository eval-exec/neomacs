;;; -*- lexical-binding: t -*-
;;; GUI oracle probe for Issue #941: cursor drawn at end of folded heading when
;;; a blank-line `'display` string (as placed by indent-bars via
;;; `char-property-alias-alist`) or string newline ends the row above point.

(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(set-frame-size (selected-frame) 100 26)

(defvar neo-941-records nil)

(defun neo-941-record (tag)
  (redisplay t)
  (let* ((w (selected-window))
         (ci (window-cursor-info w))
         (posn (posn-x-y (posn-at-point (point) w)))
         (cw (frame-char-width))
         (lh (default-line-height))
         (cx (if ci (aref ci 1) -1))
         (cy (if ci (aref ci 2) -1))
         (px (if posn (car posn) -1))
         (py (if posn (cdr posn) -1)))
    (push (format "FOLD-DISP-CURSOR %s %d %d %d %d %d %d %d"
                  tag (point) cw lh cx cy px py)
          neo-941-records)))

(defun neo-941-run ()
  ;; 1. #941 folded outline + minimal indent-bars blank-line display property
  ;;    via `char-property-alias-alist' (no external packages).
  (with-current-buffer (get-buffer-create "*941-fold*")
    (erase-buffer)
    (insert ";; * 终端与 shell\n"
            "\n"
            ";; ** vterm\n"
            "(use-package vterm\n"
            "    :ensure t\n"
            "    :config\n"
            "    (setq vterm-keymap-exceptions\n"
            "\t    (remove \"M-n\" vterm-keymap-exceptions))\n"
            "    :bind\n"
            "    (:map vterm-mode-map\n"
            "        (\"C-p\" . vterm-send-up)\n"
            "        (\"C-n\" . vterm-send-down)))\n"
            "\n"
            ";; ** new\n"
            "(+ 1 2)\n")
    (emacs-lisp-mode)
    (setq-local outline-regexp ";; \\*+ ")
    (outline-minor-mode 1)
    (setq-local char-property-alias-alist
                (copy-tree char-property-alias-alist))
    (push 'indent-bars-display (alist-get 'display char-property-alias-alist))
    (let ((inhibit-modification-hooks t))
      (put-text-property 256 257 'indent-bars-display "  | | |\n"))
    (outline-hide-body)
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (goto-char (point-min))
    (search-forward ";; ** vterm")
    (beginning-of-line)
    (recenter)
    (neo-941-record "fold-start")
    (dotimes (i 6)
      (let ((tag (if (= (% i 2) 0) "fold-Cn" "fold-Cp")))
        (ignore-errors (call-interactively (if (= (% i 2) 0) #'next-line #'previous-line)))
        (neo-941-record (format "%s-%d" tag (1+ (/ i 2))))))
    ;; Case 2 from #941: open ";; ** new", then C-p out of its body.
    (goto-char (point-min))
    (search-forward ";; ** new")
    (beginning-of-line)
    (outline-show-entry)
    (forward-line 1)
    (recenter)
    (neo-941-record "fold-body")
    (ignore-errors (call-interactively #'previous-line))
    (neo-941-record "fold-bCp"))

  ;; 2. Plain display-on-newline without fold (minimal underlying rule) + EOB.
  (with-current-buffer (get-buffer-create "*941-disp-nl*")
    (erase-buffer)
    (insert "hello\nworld\n")
    (put-text-property 6 7 'display "  | | |\n")
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (goto-char 1)
    (neo-941-record "nl-start")
    (call-interactively #'next-line)
    (neo-941-record "nl-Cn")
    (goto-char 6)
    (neo-941-record "nl-eol6")
    (goto-char 7)
    (neo-941-record "nl-6to7"))

  ;; 3. Display-on-newline at EOB.
  (with-current-buffer (get-buffer-create "*941-eob*")
    (erase-buffer)
    (insert "hello\n")
    (put-text-property 6 7 'display "  | | |\n")
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (goto-char 1)
    (neo-941-record "eob-start")
    (goto-char 7)
    (neo-941-record "eob-pt7"))

  ;; 4. Display-on-newline with display-line-numbers.
  (with-current-buffer (get-buffer-create "*941-lnum*")
    (erase-buffer)
    (setq-local display-line-numbers t)
    (insert "hello\nworld\n")
    (put-text-property 6 7 'display "  | | |\n")
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (goto-char 1)
    (neo-941-record "lnum-start")
    (call-interactively #'next-line)
    (neo-941-record "lnum-Cn"))

  ;; 5. Multi-line display string "foo\nbar" covering single char 'X'.
  (with-current-buffer (get-buffer-create "*941-multiline*")
    (erase-buffer)
    (insert "aXb\n")
    (put-text-property 2 3 'display "foo\nbar")
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (goto-char 1)
    (neo-941-record "ml-pt1")
    (goto-char 2)
    (neo-941-record "ml-pt2")
    (goto-char 3)
    (neo-941-record "ml-pt3"))

  ;; 6. Overlay before-string "PRE\n" and after-string "POST\n".
  (with-current-buffer (get-buffer-create "*941-ov-before*")
    (erase-buffer)
    (insert "world\n")
    (let ((ov (make-overlay 1 1)))
      (overlay-put ov 'before-string "PRE\n"))
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (goto-char 2)
    (neo-941-record "ovb-pt2")
    (goto-char 1)
    (neo-941-record "ovb-2to1"))

  (with-current-buffer (get-buffer-create "*941-ov-after*")
    (erase-buffer)
    (insert "hello\nworld\n")
    (let ((ov (make-overlay 6 6)))
      (overlay-put ov 'after-string "POST\n"))
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (goto-char 1)
    (neo-941-record "ova-pt1")
    (goto-char 6)
    (neo-941-record "ova-pt6")
    (goto-char 7)
    (neo-941-record "ova-pt7"))

  ;; 7. N1 (#20714): truncate-lines t (auto-hscroll-mode nil) with invisible
  ;; ellipsis clipped at the right edge. GNU xdisp.c:26695 reseats truncated
  ;; rows before xdisp.c:26806 computes `ends_in_ellipsis_p`, so the row never
  ;; scans back on row-end cursor lookup.
  (with-current-buffer (get-buffer-create "*941-n1-trunc-ellipsis*")
    (erase-buffer)
    (setq-local truncate-lines t)
    (setq-local auto-hscroll-mode nil)
    (setq-local buffer-invisibility-spec '((n1-fold . t)))
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (redisplay t)
    (let* ((w (max 10 (window-body-width)))
           (prefix (make-string (- w 2) ?a))
           (inv-start (1+ (length prefix)))
           (inv-end (+ inv-start 6)))
      (insert prefix "HIDDEN\nnext\n")
      (put-text-property inv-start inv-end 'invisible 'n1-fold)
      (goto-char 1)
      (neo-941-record "n1-pt1")
      (goto-char inv-start)
      (neo-941-record "n1-inv-start")
      (goto-char inv-end)
      (neo-941-record "n1-eol")))

  ;; 8. N2 (#20714): wrapped display string and wrapped overlay before-string
  ;; wider than the window.
  (with-current-buffer (get-buffer-create "*941-n2-wrap-disp*")
    (erase-buffer)
    (setq-local truncate-lines nil)
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (redisplay t)
    (let ((wide (make-string (+ (max 20 (window-body-width)) 10) ?D)))
      (insert "abXcd\n")
      (put-text-property 3 4 'display wide)
      (goto-char 1)
      (neo-941-record "n2a-pt1")
      (goto-char 3)
      (neo-941-record "n2a-pt3")
      (goto-char 4)
      (neo-941-record "n2a-pt4")
      (goto-char 3)
      (neo-941-record "n2a-4to3")))

  (with-current-buffer (get-buffer-create "*941-n2-wrap-ovb*")
    (erase-buffer)
    (setq-local truncate-lines nil)
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (redisplay t)
    (let ((wide (make-string (+ (max 20 (window-body-width)) 10) ?P)))
      (insert "abXYZ\n")
      (let ((ov (make-overlay 3 3)))
        (overlay-put ov 'before-string wide))
      (goto-char 1)
      (neo-941-record "n2b-pt1")
      (goto-char 3)
      (neo-941-record "n2b-pt3")
      (goto-char 4)
      (neo-941-record "n2b-pt4")
      (goto-char 3)
      (neo-941-record "n2b-4to3")))

  (with-current-buffer (get-buffer-create "*941-n2-wrap-bol*")
    (erase-buffer)
    (setq-local truncate-lines nil)
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (redisplay t)
    (let ((wide (make-string (+ (max 20 (window-body-width)) 10) ?W)))
      (insert "Xcd\n")
      (put-text-property 1 2 'display wide)
      (goto-char 2)
      (neo-941-record "n2d-pt2")
      (goto-char 1)
      (neo-941-record "n2d-2to1")))

  (with-temp-file (getenv "NEOMACS_941_RESULT_FILE")
    (dolist (line (nreverse neo-941-records))
      (insert line "\n"))
    (insert "FOLD-DISP-CURSOR-PASS\n"))
  (kill-emacs 0))

(run-with-idle-timer 0.2 nil #'neo-941-run)
