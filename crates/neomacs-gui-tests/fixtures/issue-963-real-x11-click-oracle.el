;;; issue-963-real-x11-click-oracle.el --- GH #963 real X11 click fixture -*- lexical-binding: t; -*-

(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)

(defvar issue963-x11-hint nil)

(defun issue963-x11-handler (event)
  (interactive "e")
  (let* ((start (event-start event))
         (ps (posn-string start))
         (str (car ps))
         (idx (cdr ps))
         (wh (posn-object-width-height start))
         (cw (frame-char-width))
         (ch (frame-char-height))
         (out (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (when (and out (not (string-empty-p out)))
      (with-temp-file out
        (insert
         (format "X11-CLICK: handler=t pt=%S posn-string=%S eq-hint=%S loc=%S wh-is-cell=%S point=%S\n"
                 (posn-point start)
                 (and ps (cons (substring-no-properties str) idx))
                 (and ps (eq str issue963-x11-hint))
                 (and str idx (get-text-property idx 'inlay-location str))
                 (and (consp wh) (= (car wh) cw) (= (cdr wh) ch))
                 (point)))))
    (kill-emacs 0)))

(defun issue963-x11-setup ()
  (with-current-buffer (get-buffer-create "*inlay-x11-click*")
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (remove-overlays)
    (erase-buffer)
    (insert "let x = foo();")
    (let* ((map (let ((m (make-sparse-keymap)))
                  (define-key m [mouse-1] #'issue963-x11-handler)
                  m))
           (hint (propertize
                  (concat (propertize ": " 'font-lock-face 'shadow)
                          (propertize "MyStruct"
                                      'font-lock-face 'shadow
                                      'mouse-face 'highlight
                                      'pointer 'hand
                                      'inlay-location 'struct-definition))
                  'keymap map))
           (ov (make-overlay 6 6 nil t t)))
      (setq issue963-x11-hint hint)
      (overlay-put ov 'before-string hint)
      (goto-char 1)
      (redisplay t)
      (let* ((edges (window-inside-pixel-edges))
             (cw (frame-char-width))
             (ch (frame-char-height))
             (click-x (+ (nth 0 edges) (* 7 cw) (/ cw 2)))
             (click-y (+ (nth 1 edges) (/ ch 2)))
             (ready (getenv "NEOMACS_CLICK_READY_FILE")))
        (when (and ready (not (string-empty-p ready)))
          (with-temp-file ready
            (insert (format "%d %d\n" click-x click-y))))))))

(run-at-time nil nil #'issue963-x11-setup)
