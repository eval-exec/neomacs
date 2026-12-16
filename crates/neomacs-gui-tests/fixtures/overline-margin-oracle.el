;;; overline-margin-oracle.el --- Attested GNU 31.1 GUI oracle for `overline-margin' -*- lexical-binding: t; -*-

;; Measures `window-text-pixel-size', `line-pixel-height', `posn-at-point' Y on
;; the row below an overlined row, and chrome (`window-header-line-height',
;; `window-mode-line-height', `tab-bar-height') across `overline-margin' values
;; and interactions (`:box', `line-spacing', `line-height', `raise',
;; `space-width', compositions, glyphless acronyms, blank/tab/stretch rows,
;; buffer-local/let bindings, two-window local isolation, tab-bar local value,
;; and cache invalidation).

(require 'cl-lib)

(setq inhibit-startup-screen t
      create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)

(defun ov-emit (line)
  "Write LINE to stderr and append to NEOMACS_OVERLINE_RESULT_FILE."
  (princ (concat line "\n") 'external-debugging-output)
  (let ((result-file (getenv "NEOMACS_OVERLINE_RESULT_FILE")))
    (unless result-file (error "NEOMACS_OVERLINE_RESULT_FILE is unset"))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat line "\n") nil result-file 'append 'silent))))

(defun ov-probe (label setup-fn &optional height-only-wtps)
  (with-current-buffer (get-buffer-create "*ov-oracle*")
    (kill-all-local-variables)
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (erase-buffer)
    (display-line-numbers-mode -1)
    (setq-local header-line-format nil
                tab-line-format nil
                truncate-lines nil
                line-spacing nil)
    (set-window-hscroll nil 0)
    (set-window-vscroll nil 0 t)
    (funcall setup-fn)
    (goto-char (point-min))
    (redisplay t)
    (let* ((wtps (window-text-pixel-size))
           (lph1 (progn (goto-char (point-min)) (line-pixel-height)))
           (pos2 (progn (goto-char (point-min))
                        (when (zerop (forward-line 1))
                          (cdr (posn-x-y (posn-at-point (point)))))))
           (lph2 (progn (goto-char (point-min))
                        (when (zerop (forward-line 1))
                          (line-pixel-height))))
           (mlh (window-mode-line-height))
           (hlh (window-header-line-height)))
      (ov-emit (format "OV-CASE %s wtps=%S lph1=%S pos2=%S lph2=%S mlh=%S hlh=%S"
                       label
                       (if height-only-wtps (cdr wtps) wtps)
                       lph1 pos2 lph2 mlh hlh)))))

(condition-case err
    (progn
      (set-face-attribute 'default nil :family "DejaVu Sans Mono" :height 100)
      ;; Pin the CJK fallback face to an installed Noto family so GNU and
      ;; Neomacs measure the same font metrics regardless of each host's
      ;; default Han fallback ordering.
      (set-fontset-font t ?中 "Noto Sans CJK JP")
      (set-frame-size (selected-frame) 80 30)
      (redisplay t)

      (setq overline-margin 2)
      (ov-probe "plain-10"
                (lambda () (dotimes (_ 10) (insert "hello\n"))))
      (ov-probe "ov-default-10"
                (lambda ()
                  (dotimes (_ 10)
                    (insert (propertize "hello" 'face '(:overline t)) "\n"))))

      (setq overline-margin 0)
      (ov-probe "ov-global-0"
                (lambda ()
                  (dotimes (_ 10)
                    (insert (propertize "hello" 'face '(:overline t)) "\n"))))

      (setq overline-margin 5)
      (ov-probe "ov-global-5"
                (lambda ()
                  (dotimes (_ 10)
                    (insert (propertize "hello" 'face '(:overline t)) "\n"))))

      (setq overline-margin -4)
      (ov-probe "ov-global-neg"
                (lambda ()
                  (dotimes (_ 10)
                    (insert (propertize "hello" 'face '(:overline t)) "\n"))))

      (setq overline-margin 2)
      (let ((overline-margin 7))
        (ov-probe "ov-let-7"
                  (lambda ()
                    (dotimes (_ 10)
                      (insert (propertize "hello" 'face '(:overline t)) "\n")))))
      (ov-probe "ov-after-let"
                (lambda ()
                  (dotimes (_ 10)
                    (insert (propertize "hello" 'face '(:overline t)) "\n"))))

      (ov-probe "ov-local-0"
                (lambda ()
                  (setq-local overline-margin 0)
                  (dotimes (_ 10)
                    (insert (propertize "hello" 'face '(:overline t)) "\n"))))

      (ov-probe "ov-box-pos2"
                (lambda ()
                  (insert (propertize "hello" 'face '(:overline t :box (:line-width 2)))
                          "\nworld\n"))
                t)
      (ov-probe "ov-box-neg2"
                (lambda ()
                  (insert (propertize "hello" 'face '(:overline t :box (:line-width -2)))
                          "\nworld\n"))
                t)
      (ov-probe "ov-spacing-3"
                (lambda ()
                  (setq-local line-spacing 3)
                  (insert (propertize "hello" 'face '(:overline t)) "\nworld\n")))
      (ov-probe "ov-line-height-25"
                (lambda ()
                  (insert (propertize "hello\n" 'face '(:overline t) 'line-height 25)
                          "world\n")))
      (ov-probe "ov-line-height-18"
                (lambda ()
                  (insert (propertize "hello\n" 'face '(:overline t) 'line-height 18)
                          "world\n")))
      (ov-probe "ov-raise-05"
                (lambda ()
                  (insert (propertize "hello" 'face '(:overline t) 'display '(raise 0.5))
                          "\nworld\n")))
      (ov-probe "ov-blank-newline"
                (lambda ()
                  (insert (propertize "\n" 'face '(:overline t)) "world\n")))
      (ov-probe "ov-tab-only"
                (lambda ()
                  (insert (propertize "\t" 'face '(:overline t)) "\nworld\n")))
      (ov-probe "ov-stretch-only"
                (lambda ()
                  (insert (propertize " " 'display '(space :width 5) 'face '(:overline t))
                          "\nworld\n")))
      (ov-probe "ov-space-width"
                (lambda ()
                  (insert (propertize " " 'display '(space-width 2) 'face '(:overline t))
                          "\nworld\n")))
      (ov-probe "ov-mixed-row"
                (lambda ()
                  (insert "plain " (propertize "ov" 'face '(:overline t)) "\nworld\n")))
      (ov-probe "ov-header-line"
                (lambda ()
                  (setq-local header-line-format (propertize "HDR" 'face '(:overline t)))
                  (insert "hello\n")))
      (ov-probe "ov-mode-line"
                (lambda ()
                  (setq-local mode-line-format (propertize "ML" 'face '(:overline t)))
                  (insert "hello\n")))

      ;; Non-overline companion rows (boxed tab, box+raise, fallback-font+raise).
      (ov-probe "box-tab-only"
                (lambda ()
                  (insert (propertize "\t" 'face '(:box (:line-width 2))) "\nworld\n")))
      (ov-probe "box-raise-no-ov"
                (lambda ()
                  (insert (propertize "hello" 'face '(:box (:line-width 2)) 'display '(raise 0.5))
                          "\nworld\n"))
                t)
      (ov-probe "fallback-raise-no-ov"
                (lambda ()
                  (insert (propertize "中" 'display '(raise 0.5)) "\nworld\n")))

      ;; Composition with `:overline t' (GNU `xdisp.c:34271-34272, 34315-34316').
      (ov-probe "ov-composition"
                (lambda ()
                  (auto-composition-mode 1)
                  (insert (propertize "e\u0301" 'face '(:overline t)) "\nworld\n")))

      ;; Glyphless acronym with `:overline t' must add 0 px overline margin
      ;; (GNU `produce_glyphless_glyph', `src/xdisp.c:33429').
      (let ((tbl (make-char-table 'glyphless-char-display))
            plain-lph ov-lph)
        (set-char-table-range tbl #x200b "ZWS")
        (with-current-buffer (get-buffer-create "*ov-glyphless*")
          (kill-all-local-variables)
          (switch-to-buffer (current-buffer))
          (delete-other-windows)
          (setq-local header-line-format nil tab-line-format nil line-spacing nil)
          (setq-local glyphless-char-display tbl)
          (erase-buffer)
          (insert "\u200b\nworld\n")
          (goto-char (point-min))
          (redisplay t)
          (setq plain-lph (line-pixel-height))
          (erase-buffer)
          (insert (propertize "\u200b" 'face '(:overline t)) "\nworld\n")
          (goto-char (point-min))
          (redisplay t)
          (setq ov-lph (line-pixel-height)))
        (ov-emit (format "OV-CASE ov-glyphless-acronym-delta delta=%d" (- ov-lph plain-lph))))

      ;; Two windows showing buffers with different `setq-local overline-margin'.
      (let ((b1 (get-buffer-create "*ov-win-1*"))
            (b2 (get-buffer-create "*ov-win-2*")))
        (with-current-buffer b1
          (kill-all-local-variables)
          (erase-buffer)
          (setq-local header-line-format nil tab-line-format nil line-spacing nil
                      overline-margin 0)
          (insert (propertize "hello" 'face '(:overline t)) "\nworld\n"))
        (with-current-buffer b2
          (kill-all-local-variables)
          (erase-buffer)
          (setq-local header-line-format nil tab-line-format nil line-spacing nil
                      overline-margin 6)
          (insert (propertize "hello" 'face '(:overline t)) "\nworld\n"))
        (delete-other-windows)
        (let* ((w1 (selected-window))
               (w2 (split-window-below)))
          (set-window-buffer w1 b1)
          (set-window-buffer w2 b2)
          (redisplay t)
          (let ((h1 (with-selected-window w1 (goto-char (point-min)) (line-pixel-height)))
                (h2 (with-selected-window w2 (goto-char (point-min)) (line-pixel-height))))
            (ov-emit (format "OV-CASE ov-two-windows w1=%d w2=%d" h1 h2)))
          (delete-other-windows)))

      ;; Tab bar uses the selected window buffer's local `overline-margin'
      ;; (GNU `redisplay_tab_bar' inside `redisplay_window', `src/xdisp.c:21530').
      (tab-bar-mode 1)
      (set-face-attribute 'tab-bar nil :overline t)
      (let (tbh2 tbh8)
        (with-current-buffer (get-buffer-create "*ov-tabbar*")
          (kill-all-local-variables)
          (switch-to-buffer (current-buffer))
          (delete-other-windows)
          (erase-buffer)
          (insert "hello\n")
          (setq-local overline-margin 2)
          (redisplay t)
          (setq tbh2 (tab-bar-height nil t))
          (setq-local overline-margin 8)
          (redisplay t)
          (setq tbh8 (tab-bar-height nil t)))
        (ov-emit (format "OV-CASE ov-tab-bar-local delta=%d" (- tbh8 tbh2))))
      (tab-bar-mode -1)

      ;; Cache invalidation: mutate `overline-margin' without touching buffer text.
      (with-current-buffer (get-buffer-create "*ov-inval*")
        (kill-all-local-variables)
        (switch-to-buffer (current-buffer))
        (delete-other-windows)
        (erase-buffer)
        (setq-local header-line-format nil
                    tab-line-format nil
                    line-spacing nil)
        (dotimes (_ 5)
          (insert (propertize "hello" 'face '(:overline t)) "\n"))
        (goto-char (point-min))
        (setq overline-margin 2)
        (redisplay t)
        (let ((before-wtps (window-text-pixel-size))
              (before-lph (progn (goto-char (point-min)) (line-pixel-height)))
              (before-pos2 (progn (goto-char (point-min))
                                  (forward-line 1)
                                  (cdr (posn-x-y (posn-at-point (point)))))))
          (setq overline-margin 6)
          (redisplay t)
          (let ((after-wtps (window-text-pixel-size))
                (after-lph (progn (goto-char (point-min)) (line-pixel-height)))
                (after-pos2 (progn (goto-char (point-min))
                                   (forward-line 1)
                                   (cdr (posn-x-y (posn-at-point (point)))))))
            (ov-emit (format "OV-CASE ov-invalidation before=%S/%S/%S after=%S/%S/%S"
                             before-wtps before-lph before-pos2
                             after-wtps after-lph after-pos2)))))

      (ov-emit "OVERLINE-MARGIN-PASS")
      (kill-emacs 0))
  (error
   (ignore-errors (ov-emit (format "OVERLINE-MARGIN-FAIL %S" err)))
   (kill-emacs 1)))
