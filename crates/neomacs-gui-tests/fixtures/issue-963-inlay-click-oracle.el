;;; issue-963-inlay-click-oracle.el --- GH #963 GUI oracle fixture -*- lexical-binding: t; -*-

(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)

(defvar repro-clicked nil)
(defvar issue963-lines nil)

(defun issue963-record (line)
  (push line issue963-lines))

(defun repro-inlay-handler (event)
  (interactive "e")
  (let* ((pos-data (posn-string (event-start event)))
         (str (car pos-data))
         (idx (cdr pos-data)))
    (setq repro-clicked
          (list :handler-called t
                :charpos idx
                :location (and str idx (get-text-property idx 'inlay-location str))))))

(defun issue963-make-hint ()
  (let ((map (let ((m (make-sparse-keymap)))
               (define-key m [mouse-1] #'repro-inlay-handler)
               m)))
    (propertize
     (concat (propertize ": " 'font-lock-face 'shadow)
             (propertize "MyStruct"
                         'font-lock-face 'shadow
                         'mouse-face 'highlight
                         'pointer 'hand
                         'inlay-location 'struct-definition))
     'keymap map)))

(defun issue963-fmt-posn (label p orig cw ch)
  (let ((print-escape-newlines t)
        (ps (posn-string p))
        (wh (posn-object-width-height p))
        (dxdy (posn-object-x-y p)))
    (format "ISSUE963 %s pt=%S colrow=%S dx=%S dy-in-cell=%S wh-is-cell=%S ps=%S eq=%S"
            label
            (posn-point p)
            (posn-actual-col-row p)
            (car dxdy)
            (and (integerp (cdr dxdy)) (>= (cdr dxdy) 0) (< (cdr dxdy) ch))
            (and (consp wh) (= (car wh) cw) (= (cdr wh) ch))
            (and ps (cons (substring-no-properties (car ps)) (cdr ps)))
            (and ps (eq (car ps) orig)))))

(defun issue963-setup-click-case (label kind)
  (with-current-buffer (get-buffer-create "*inlay-repro*")
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (remove-overlays)
    (erase-buffer)
    (setq repro-clicked nil)
    (insert "let x = foo();")
    (let* ((hint (issue963-make-hint)))
      (pcase kind
        ('before-string
         (let ((ov (make-overlay 6 6 nil t t)))
           (overlay-put ov 'before-string hint)))
        ('after-string
         (let ((ov (make-overlay 1 6 nil t t)))
           (overlay-put ov 'after-string hint)))
        ('display-string
         (put-text-property 6 7 'display hint)))
      (goto-char 1)
      (redisplay t)
      (let* ((cw (frame-char-width))
             (ch (frame-char-height))
             (y (/ ch 2))
             ;; "let x" = cols 0..4, ": " = cols 5..6, "MyStruct" = cols 7..14
             ;; Click center of 'M' (col 7 = char index 2 of hint)
             (x (+ (* 7 cw) (/ cw 2)))
             (posn (posn-at-x-y x y nil nil))
             (ps (posn-string posn))
             (wh (posn-object-width-height posn)))
        (issue963-record
         (format "ISSUE963 %s-PROBE pt=%S posn-string=%S eq-hint=%S loc=%S wh-is-cell=%S mouse-1-binding=%S"
                 label
                 (posn-point posn)
                 (and ps (cons (substring-no-properties (car ps)) (cdr ps)))
                 (and ps (eq (car ps) hint))
                 (and ps (get-text-property (cdr ps) 'inlay-location (car ps)))
                 (and (consp wh) (= (car wh) cw) (= (cdr wh) ch))
                 (key-binding [mouse-1] nil nil posn)))
        (unless (eq kind 'display-string)
          (let* ((pat (posn-at-point 6))
                 (pat-ps (posn-string pat)))
            (issue963-record
             (format "ISSUE963 %s-PAT6 pt=%S colrow=%S posn-string=%S"
                     label
                     (posn-point pat)
                     (posn-actual-col-row pat)
                     pat-ps))))
        ;; Simulate a left click (down-mouse-1 followed by mouse-1)
        (setq unread-command-events
              (list (list 'down-mouse-1 posn) (list 'mouse-1 posn)))))))

(defun issue963-record-after-click (label)
  (issue963-record
   (format "ISSUE963 %s-AFTER-CLICK point=%S clicked=%S"
           label (point) repro-clicked)))

(defun issue963-run-static-probes ()
  (with-current-buffer (get-buffer-create "*inlay-repro*")
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (let ((cw (frame-char-width))
          (ch (frame-char-height))
          (print-escape-newlines t))
      ;; Embedded newline "BE\nFO" in before-string at (6 6)
      (remove-overlays)
      (erase-buffer)
      (insert "let x = foo();")
      (let* ((s (copy-sequence "BE\nFO"))
             (ov (make-overlay 6 6 nil t t)))
        (overlay-put ov 'before-string s)
        (goto-char 6)
        (redisplay t)
        (issue963-record (issue963-fmt-posn "NL-B" (posn-at-x-y (+ (* 5 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "NL-E" (posn-at-x-y (+ (* 6 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "NL-EOL0" (posn-at-x-y (+ (* 7 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "NL-EOL0-FAR" (posn-at-x-y (+ (* 10 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "NL-F" (posn-at-x-y (+ (* 0 cw) 2) (+ ch (/ ch 2))) s cw ch))
        (issue963-record (issue963-fmt-posn "NL-O" (posn-at-x-y (+ (* 1 cw) 2) (+ ch (/ ch 2))) s cw ch))
        (issue963-record (issue963-fmt-posn "NL-BUF" (posn-at-x-y (+ (* 2 cw) 2) (+ ch (/ ch 2))) s cw ch))
        (issue963-record (issue963-fmt-posn "NL-PAT6" (posn-at-point 6) s cw ch)))

      ;; EOB before-string "EOB" at (4 4)
      (remove-overlays)
      (erase-buffer)
      (insert "abc")
      (let* ((s (copy-sequence "EOB"))
             (ov (make-overlay 4 4 nil t t)))
        (overlay-put ov 'before-string s)
        (goto-char 4)
        (redisplay t)
        (issue963-record (issue963-fmt-posn "EOB-E" (posn-at-x-y (+ (* 3 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "EOB-B" (posn-at-x-y (+ (* 5 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "EOB-PAST" (posn-at-x-y (+ (* 6 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "EOB-PAT4" (posn-at-point 4) s cw ch)))

      ;; MEDIUM 4a: EOB after-string "X\n" (trailing newline)
      (remove-overlays)
      (erase-buffer)
      (insert "abc")
      (let* ((s (copy-sequence "X\n"))
             (ov (make-overlay 4 4)))
        (overlay-put ov 'after-string s)
        (goto-char 4)
        (redisplay t)
        (let ((pvw (pos-visible-in-window-p 4 nil t)))
          (issue963-record
           (format "ISSUE963 EOB-XNL-PVW visible=%S x-zero=%S y-row1=%S"
                   (consp pvw)
                   (and (consp pvw) (= (nth 0 pvw) 0))
                   (and (consp pvw) (= (nth 1 pvw) ch)))))
        (issue963-record (issue963-fmt-posn "EOB-XNL-PAT4" (posn-at-point 4) s cw ch))
        (issue963-record (issue963-fmt-posn "EOB-XNL-R0X" (posn-at-x-y (+ (* 3 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "EOB-XNL-R0EOL" (posn-at-x-y (+ (* 4 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "EOB-XNL-R1C0" (posn-at-x-y 2 (+ ch (/ ch 2))) s cw ch)))

      ;; MEDIUM 4b: EOB after-string "X\nY" (multi-line tail)
      (remove-overlays)
      (erase-buffer)
      (insert "abc")
      (let* ((s (copy-sequence "X\nY"))
             (ov (make-overlay 4 4)))
        (overlay-put ov 'after-string s)
        (goto-char 4)
        (redisplay t)
        (let ((pvw (pos-visible-in-window-p 4 nil t)))
          (issue963-record
           (format "ISSUE963 EOB-XNY-PVW visible=%S x-col1=%S y-row1=%S"
                   (consp pvw)
                   (and (consp pvw) (= (nth 0 pvw) cw))
                   (and (consp pvw) (= (nth 1 pvw) ch)))))
        (issue963-record (issue963-fmt-posn "EOB-XNY-PAT4" (posn-at-point 4) s cw ch))
        (issue963-record (issue963-fmt-posn "EOB-XNY-R0X" (posn-at-x-y (+ (* 3 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "EOB-XNY-R0EOL" (posn-at-x-y (+ (* 4 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "EOB-XNY-R1Y" (posn-at-x-y 2 (+ ch (/ ch 2))) s cw ch))
        (issue963-record (issue963-fmt-posn "EOB-XNY-R1PAST" (posn-at-x-y (+ cw 2) (+ ch (/ ch 2))) s cw ch)))

      ;; Control char "\C-aZ" multi-glyph expansion in before-string
      (remove-overlays)
      (erase-buffer)
      (insert "ab")
      (let* ((s (copy-sequence "\C-aZ"))
             (ov (make-overlay 2 2 nil t t)))
        (overlay-put ov 'before-string s)
        (goto-char 2)
        (redisplay t)
        (issue963-record (issue963-fmt-posn "CTRL-0" (posn-at-x-y (+ (* 1 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "CTRL-1" (posn-at-x-y (+ (* 2 cw) 2) (/ ch 2)) s cw ch))
        (issue963-record (issue963-fmt-posn "CTRL-Z" (posn-at-x-y (+ (* 3 cw) 2) (/ ch 2)) s cw ch)))

      ;; MEDIUM 6: scaled :height 0.8 face (eglot-inlay-hint-face style) with numeric wh
      (remove-overlays)
      (erase-buffer)
      (insert "let x = foo();")
      (let* ((hint (propertize ": MyStruct" 'face '(:height 0.8)))
             (ov (make-overlay 6 6 nil t t)))
        (overlay-put ov 'before-string hint)
        (goto-char 1)
        (redisplay t)
        (let* ((p0 (posn-at-x-y (+ (* 5 cw) 2) (/ ch 2)))
               (wh0 (posn-object-width-height p0))
               (ps0 (posn-string p0))
               (scaled-w0 (string-pixel-width (propertize ":" 'face '(:height 0.8))))
               (p2 (posn-at-x-y (+ (* 5 cw) (* 2 (car wh0)) 2) (/ ch 2)))
               (wh2 (posn-object-width-height p2))
               (ps2 (posn-string p2))
               (scaled-w2 (string-pixel-width (propertize "M" 'face '(:height 0.8)))))
          (issue963-record
           (format "ISSUE963 SCALED-0.8-P0 pt=%S dx=%S wh=%S matches-scaled-w=%S smaller-than-cell=%S ps=%S eq=%S"
                   (posn-point p0)
                   (car (posn-object-x-y p0))
                   wh0
                   (and (consp wh0) (= (car wh0) scaled-w0))
                   (and (consp wh0) (< (car wh0) cw) (< (cdr wh0) ch))
                   (and ps0 (cons (substring-no-properties (car ps0)) (cdr ps0)))
                   (and ps0 (eq (car ps0) hint))))
          (issue963-record
           (format "ISSUE963 SCALED-0.8-P2 pt=%S dx=%S wh=%S matches-scaled-w=%S smaller-than-cell=%S ps=%S eq=%S"
                   (posn-point p2)
                   (car (posn-object-x-y p2))
                   wh2
                   (and (consp wh2) (= (car wh2) scaled-w2))
                   (and (consp wh2) (< (car wh2) cw) (< (cdr wh2) ch))
                   (and ps2 (cons (substring-no-properties (car ps2)) (cdr ps2)))
                   (and ps2 (eq (car ps2) hint))))))

      ;; Distinct overlay strings with identical text (`equal` but not `eq`)
      ;; must keep distinct `eq` identities and text properties in `posn-string`.
      (remove-overlays)
      (erase-buffer)
      (insert "let a = 1;\nlet b = 2;\n")
      (let* ((h1 (propertize (copy-sequence ": i32") 'inlay-location 'first-def))
             (h2 (propertize (copy-sequence ": i32") 'inlay-location 'second-def))
             (ov1 (make-overlay 6 6 nil t t))
             (ov2 (make-overlay 17 17 nil t t)))
        (overlay-put ov1 'before-string h1)
        (overlay-put ov2 'before-string h2)
        (goto-char 1)
        (redisplay t)
        (let* ((p1 (posn-at-x-y (+ (* 7 cw) 2) (/ ch 2)))
               (ps1 (posn-string p1))
               (p2 (posn-at-x-y (+ (* 7 cw) 2) (+ ch (/ ch 2))))
               (ps2 (posn-string p2)))
          (issue963-record
           (format "ISSUE963 DUP-HINT-1 pt=%S eq1=%S loc=%S ps=%S"
                   (posn-point p1)
                   (and ps1 (eq (car ps1) h1))
                   (and ps1 (get-text-property (cdr ps1) 'inlay-location (car ps1)))
                   (and ps1 (cons (substring-no-properties (car ps1)) (cdr ps1)))))
          (issue963-record
           (format "ISSUE963 DUP-HINT-2 pt=%S eq2=%S loc=%S ps=%S"
                   (posn-point p2)
                   (and ps2 (eq (car ps2) h2))
                   (and ps2 (get-text-property (cdr ps2) 'inlay-location (car ps2)))
                   (and ps2 (cons (substring-no-properties (car ps2)) (cdr ps2)))))))))

  (let ((out (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (when (and out (not (string-empty-p out)))
      (with-temp-file out
        (dolist (line (nreverse issue963-lines))
          (insert line "\n"))
        (insert "ISSUE963-PASS\n"))))
  (kill-emacs 0))

(defun issue963-step-1 ()
  (issue963-setup-click-case "BEFORE" 'before-string)
  (run-with-idle-timer 0 nil #'issue963-step-2))

(defun issue963-step-2 ()
  (issue963-record-after-click "BEFORE")
  (issue963-setup-click-case "AFTER" 'after-string)
  (run-with-idle-timer 0 nil #'issue963-step-3))

(defun issue963-step-3 ()
  (issue963-record-after-click "AFTER")
  (issue963-setup-click-case "DISPLAY" 'display-string)
  (run-with-idle-timer 0 nil #'issue963-step-4))

(defun issue963-step-4 ()
  (issue963-record-after-click "DISPLAY")
  (issue963-run-static-probes))

(run-with-idle-timer 0 nil #'issue963-step-1)
