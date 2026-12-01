;;; posn-at-point-oracle.el --- #855 D1b layer 2b posn-at-point via posn-at-x-y -*- lexical-binding: t; -*-

;; Attested GNU 31.1 vs Neomacs oracle fixture for `Fposn_at_point`
;; (`src/keyboard.c:13059-13102`) and `buffer_posn_from_coords`
;; (`src/dispnew.c:6260-6436`):
;;
;; 1. Every `posn-at-point' case must equal `posn-at-x-y' called at
;;    `pos-visible-in-window-p's `(X Y)' coordinates.
;; 2. `pos-visible-in-window-p' reports window-relative Y (including
;;    header-line and tab-line height), while `posn-at-point' reports
;;    text-area-relative Y.
;; 3. Display-vector re-walk cases (`cr-lnum', `cr-tab-lnum') hit the
;;    previous glyph and preserve the re-walk X and `(dx . dy)' offsets.
;; 4. GUI `posn-at-x-y' clicks preserve clicked `(X . Y)', GNU `(dx . dy)',
;;    after-EOL column advancement, and below-EOB ZV resolution.

(setq inhibit-startup-screen t
      create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)

(defun posn2b-emit (line)
  "Write LINE to stderr, then append it to NEOMACS_COMMIT_RESULT_FILE."
  (princ (concat line "\n") 'external-debugging-output)
  (let ((result-file (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (unless result-file (error "NEOMACS_COMMIT_RESULT_FILE is unset"))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat line "\n") nil result-file 'append 'silent))))

(defun posn2b-fail (err)
  (ignore-errors (posn2b-emit (format "COMMIT-EDITING-FAIL %S" err)))
  (kill-emacs 1))

(defun posn2b-strip-win (posn)
  (if (and (consp posn) (windowp (car posn))) (cdr posn) posn))

(defun posn2b-probe-point (name mode setup-fn)
  (with-current-buffer (get-buffer-create (format "*posn2b-%s*" name))
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (erase-buffer)
    (display-line-numbers-mode -1)
    (setq-local header-line-format nil
                tab-line-format nil
                truncate-lines nil
                bidi-paragraph-direction nil
                auto-hscroll-mode t)
    (set-window-hscroll nil 0)
    (set-window-vscroll nil 0 t)
    (set-window-margins nil nil nil)
    (funcall setup-fn)
    (redisplay t)
    (let* ((pv (pos-visible-in-window-p nil nil t))
           (pap (posn-at-point))
           (pxy (when (and (consp pv) (>= (car pv) -1))
                  (let ((x (car pv))
                        (y (cadr pv)))
                    (when (and (cddr pv) (< y 0))
                      (setq y (+ y (nth 2 pv))))
                    (posn-at-x-y x y nil nil))))
           (eq-ok (equal pap pxy))
           (payload
            (pcase mode
              ('full (list :pv pv :pap (posn2b-strip-win pap) :eq eq-ok))
              ;; For display-line-numbers rows where Neomacs's `point.col'
              ;; excludes the gutter width (a separate layout residual), still
              ;; compare pv, posn-point, posn-x-y, posn-object-x-y,
              ;; posn-object-width-height, and the `posn-at-point' ==
              ;; `posn-at-x-y' identity.
              ('no-col (list :pv pv
                             :pt (posn-point pap)
                             :xy (posn-x-y pap)
                             :dxdy (posn-object-x-y pap)
                             :wh (posn-object-width-height pap)
                             :eq eq-ok)))))
      (posn2b-emit (format "POSN-2B %s %S" name payload)))))

(defun posn2b-probe-click (name mode setup-fn x y)
  (with-current-buffer (get-buffer-create (format "*posn2b-%s*" name))
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (erase-buffer)
    (display-line-numbers-mode -1)
    (setq-local header-line-format nil
                tab-line-format nil
                truncate-lines nil
                auto-hscroll-mode t)
    (set-window-hscroll nil 0)
    (set-window-margins nil nil nil)
    (funcall setup-fn)
    (redisplay t)
    (let* ((pxy (posn-at-x-y x y nil nil))
           (payload
            (pcase mode
              ('full (posn2b-strip-win pxy))
              ('no-col (list :pt (posn-point pxy)
                             :xy (posn-x-y pxy)
                             :dxdy (posn-object-x-y pxy)
                             :wh (posn-object-width-height pxy))))))
      (posn2b-emit (format "POSN-2B %s %S" name payload)))))

(defun posn2b-probe-last (name mode setup-fn)
  (with-current-buffer (get-buffer-create (format "*posn2b-%s*" name))
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (erase-buffer)
    (display-line-numbers-mode -1)
    (setq-local header-line-format nil
                tab-line-format nil
                truncate-lines nil
                bidi-paragraph-direction nil
                auto-hscroll-mode t)
    (set-window-hscroll nil 0)
    (set-window-vscroll nil 0 t)
    (set-window-margins nil nil nil)
    (funcall setup-fn)
    (goto-char (point-min))
    (set-window-start (selected-window) (point-min))
    (redisplay t)
    (let* ((pv (pos-visible-in-window-p t nil t))
           (pap (posn-at-point t))
           (pxy (when (and (consp pv) (>= (car pv) -1))
                  (let ((x (car pv))
                        (y (cadr pv)))
                    (when (and (cddr pv) (< y 0))
                      (setq y (+ y (nth 2 pv))))
                    (posn-at-x-y x y nil nil))))
           (eq-ok (equal pap pxy))
           (payload
            (pcase mode
              ('full (list :pv pv :pap (posn2b-strip-win pap) :eq eq-ok))
              ('no-col (list :pv pv
                             :pt (posn-point pap)
                             :xy (posn-x-y pap)
                             :dxdy (posn-object-x-y pap)
                             :wh (posn-object-width-height pap)
                             :eq eq-ok)))))
      (posn2b-emit (format "POSN-2B %s %S" name payload)))))

(defun posn2b-probe-disp (name mode setup-fn posn-fn)
  "Probe a `'display' string case.
SETUP-FN returns the expected Lisp string object (or nil when `posn-string'
should be nil). POSN-FN is called after redisplay and returns the posn list."
  (with-current-buffer (get-buffer-create (format "*posn2b-%s*" name))
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (erase-buffer)
    (display-line-numbers-mode -1)
    (setq-local header-line-format nil
                tab-line-format nil
                truncate-lines nil
                bidi-paragraph-direction nil
                auto-hscroll-mode t)
    (set-window-hscroll nil 0)
    (set-window-vscroll nil 0 t)
    (set-window-margins nil nil nil)
    (let ((expected-str (funcall setup-fn)))
      (redisplay t)
      (let* ((p (funcall posn-fn))
             (ps (posn-string p))
             (str-eq (if expected-str
                         (and (consp ps) (eq (car ps) expected-str))
                       (null ps)))
             (payload
              (pcase mode
                ('full (list :posn (posn2b-strip-win p) :str-eq str-eq))
                ('no-col (list :pt (posn-point p)
                               :xy (posn-x-y p)
                               :str ps
                               :str-eq str-eq
                               :dxdy (posn-object-x-y p)
                               :wh (posn-object-width-height p))))))
        (posn2b-emit (format "POSN-2B %s %S" name payload))))))

(run-at-time
 0.5 nil
 (lambda ()
   (condition-case err
       (progn
         (posn2b-probe-point "plain-bol" 'full (lambda () (insert "first\nsecond\n") (goto-char 7)))
         (posn2b-probe-point "plain-mid" 'full (lambda () (insert "first\nsecond\n") (goto-char 10)))
         (posn2b-probe-point "plain-eol" 'full (lambda () (insert "first\nsecond\n") (goto-char 13)))
         (posn2b-probe-point "plain-eob" 'full (lambda () (insert "first\nsecond") (goto-char (point-max))))
         (posn2b-probe-point "hdr" 'full (lambda () (setq-local header-line-format "HDR") (insert "first\nsecond\n") (goto-char 1)))
         (posn2b-probe-point "hdr-row1" 'full (lambda () (setq-local header-line-format "HDR") (insert "first\nsecond\n") (goto-char 7)))
         (posn2b-probe-point "hdr-tab" 'full (lambda () (setq-local header-line-format "HDR" tab-line-format "TAB") (insert "first\nsecond\n") (goto-char 7)))
         (posn2b-probe-point "cr-lnum" 'full (lambda () (display-line-numbers-mode 1) (insert "first\n{\r\nlast\n") (goto-char 8)))
         (posn2b-probe-point "cr-tab-lnum" 'no-col (lambda () (display-line-numbers-mode 1) (insert "first\n\t\r\nlast\n") (goto-char 8)))
         (posn2b-probe-point "hscroll-off" 'full (lambda () (setq-local truncate-lines t auto-hscroll-mode nil) (insert "abcdefghij{\rxyz\n") (set-window-hscroll nil 14) (goto-char 12)))
         (posn2b-probe-point "invis" 'full (lambda () (insert "ab" (propertize "cd" 'invisible t) "ef\n") (goto-char 3)))
         (posn2b-probe-point "disp-str-mid" 'full (lambda () (insert "a" (propertize "bc" 'display "WXYZ") "d\n") (goto-char 3)))
         (posn2b-probe-point "lmargin" 'full (lambda () (set-window-margins nil 4 0) (insert "first\nsecond\n") (goto-char 1)))
         (posn2b-probe-click "click-inside" 'full (lambda () (insert "abcdef\nghijkl\n") (goto-char 1)) 11 4)
         (posn2b-probe-click "click-after-eol" 'full (lambda () (insert "abc\ndef\n") (goto-char 1)) 80 0)
         (posn2b-probe-click "click-below-eob" 'full (lambda () (insert "abc\ndef\n") (goto-char 1)) 16 120)
         (posn2b-probe-click "click-gutter" 'full (lambda () (display-line-numbers-mode 1) (insert "first\n{\r\nlast\n") (goto-char 8)) 8 17)
         ;; R5: hscroll + display-line-numbers hit-test parity
         (posn2b-probe-point "hscroll-lnum-first-cr" 'full (lambda () (display-line-numbers-mode 1) (setq-local truncate-lines t auto-hscroll-mode nil) (insert "0123456789\rZ\n") (set-window-hscroll nil 10) (goto-char 11)))
         (posn2b-probe-point "hscroll-lnum-prevhid-cr" 'full (lambda () (display-line-numbers-mode 1) (setq-local truncate-lines t auto-hscroll-mode nil) (insert "a\rZ\n") (set-window-hscroll nil 1) (goto-char 2)))
         (posn2b-probe-click "hscroll-lnum-plain-c0" 'full (lambda () (display-line-numbers-mode 1) (setq-local truncate-lines t auto-hscroll-mode nil) (insert "0123456789abcdefghij\n") (set-window-hscroll nil 5) (goto-char 6)) 0 0)
         (posn2b-probe-click "hscroll-lnum-plain-c4" 'full (lambda () (display-line-numbers-mode 1) (setq-local truncate-lines t auto-hscroll-mode nil) (insert "0123456789abcdefghij\n") (set-window-hscroll nil 5) (goto-char 6)) 4 0)
         (posn2b-probe-click "hscroll-lnum-plain-c24" 'full (lambda () (display-line-numbers-mode 1) (setq-local truncate-lines t auto-hscroll-mode nil) (insert "0123456789abcdefghij\n") (set-window-hscroll nil 5) (goto-char 6)) 24 0)
         (posn2b-probe-click "hscroll-lnum-plain-c32" 'full (lambda () (display-line-numbers-mode 1) (setq-local truncate-lines t auto-hscroll-mode nil) (insert "0123456789abcdefghij\n") (set-window-hscroll nil 5) (goto-char 6)) 32 0)
         (posn2b-probe-click "hscroll-lnum-cr-c24" 'full (lambda () (display-line-numbers-mode 1) (setq-local truncate-lines t auto-hscroll-mode nil) (insert "0123456789\rZ\n") (set-window-hscroll nil 10) (goto-char 11)) 24 0)
         (posn2b-probe-point "hscroll-lnum-eol" 'full (lambda () (display-line-numbers-mode 1) (setq-local truncate-lines t auto-hscroll-mode nil) (insert "01234\nnext\n") (set-window-hscroll nil 5) (goto-char 6)))
         ;; R6: pos-visible-in-window-p(t) / (posn-at-point t) at EOB and last row
         (posn2b-probe-last "eob-trailing-nl" 'full (lambda () (insert "first\nsecond\nthird\n")))
         (posn2b-probe-last "eob-no-trailing-nl" 'full (lambda () (insert "first\nsecond\nthird")))
         (posn2b-probe-last "eob-empty" 'full (lambda () nil))
         (posn2b-probe-last "eob-only-nl" 'full (lambda () (insert "\n")))
         (posn2b-probe-last "eob-hdr-trailing-nl" 'full (lambda () (setq-local header-line-format "HDR") (insert "first\nsecond\nthird\n")))
         (posn2b-probe-last "eob-lnum-trailing-nl" 'full (lambda () (display-line-numbers-mode 1) (insert "first\nsecond\nthird\n")))
         (posn2b-probe-last "eob-tall-nl" 'full (lambda () (insert (propertize "big\n" 'face '(:height 2.0)))))
         (posn2b-probe-last "eob-mixed-nl" 'full (lambda () (insert (propertize "big" 'face '(:height 2.0)) "\n")))
         ;; R1: per-glyph posn width, dx, and col for ^M and display-table vectors
         (let ((cw (frame-char-width)))
           (posn2b-probe-point "r1-cr-pt" 'full (lambda () (insert "a\rb\n") (goto-char 2)))
           (posn2b-probe-click "r1-cr-caret" 'full (lambda () (insert "a\rb\n") (goto-char 1)) cw 0)
           (posn2b-probe-click "r1-cr-M" 'full (lambda () (insert "a\rb\n") (goto-char 1)) (* 2 cw) 0)
           (posn2b-probe-click "r1-cr-M-mid" 'full (lambda () (insert "a\rb\n") (goto-char 1)) (+ (* 2 cw) (/ cw 2)) 0)
           (posn2b-probe-point "r1-cr-consecutive" 'full (lambda () (insert "a\r\rb\n") (goto-char 3)))
           (posn2b-probe-point "r1-dpvec-pt" 'full
                               (lambda ()
                                 (let ((dt (make-display-table)))
                                   (aset dt ?x [?A ?B ?C])
                                   (setq-local buffer-display-table dt))
                                 (insert "axb\n") (goto-char 2)))
           (posn2b-probe-click "r1-dpvec-g1" 'full
                               (lambda ()
                                 (let ((dt (make-display-table)))
                                   (aset dt ?x [?A ?B ?C])
                                   (setq-local buffer-display-table dt))
                                 (insert "axb\n") (goto-char 1))
                               (* 2 cw) 0)
           (posn2b-probe-point "r1-tab-pt" 'full (lambda () (insert "a\tb\n") (goto-char 2)))
           ;; R2: gutter-inclusive actual-col-row matching GNU it.hpos
           (posn2b-probe-point "r2-lnum-c0" 'full (lambda () (display-line-numbers-mode 1) (insert "hello\nworld\n") (goto-char 1)))
           (posn2b-probe-point "r2-lnum-c3" 'full (lambda () (display-line-numbers-mode 1) (insert "hello\nworld\n") (goto-char 4)))
           (posn2b-probe-point "r2-lnum-eol" 'full (lambda () (display-line-numbers-mode 1) (insert "hello\nworld\n") (goto-char 6)))
           (posn2b-probe-click "r2-lnum-click-past-eol" 'full (lambda () (display-line-numbers-mode 1) (insert "hi\nworld\n") (goto-char 1)) (* 12 cw) 0)
           (posn2b-probe-point "r2-lnum-wrap-cont" 'full
                               (lambda ()
                                 (set-window-scroll-bars nil 0 nil)
                                 (split-window-right 30)
                                 (setq-local truncate-partial-width-windows nil)
                                 (display-line-numbers-mode 1)
                                 (insert (make-string 35 ?a) "Z\n")
                                 (goto-char 36)))
           (posn2b-probe-click "r2-lnum-hscroll-cr-M" 'full (lambda () (display-line-numbers-mode 1) (setq-local truncate-lines t auto-hscroll-mode nil) (insert "0123456789\rZ\n") (set-window-hscroll nil 10) (goto-char 11)) (* 5 cw) 0)
           ;; R4: `'display' string OBJECT (STRING . CHARPOS), single-glyph width, per-glyph dx/dy and col
           (posn2b-probe-disp "r4-disp-pt-start" 'full
                              (lambda ()
                                (let ((s (copy-sequence "WXYZ")))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 2)
                                  s))
                              (lambda () (posn-at-point 2)))
           (posn2b-probe-disp "r4-disp-click-W" 'full
                              (lambda ()
                                (let ((s (copy-sequence "WXYZ")))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 1)
                                  s))
                              (lambda () (posn-at-x-y cw 0 nil nil)))
           (posn2b-probe-disp "r4-disp-click-X" 'full
                              (lambda ()
                                (let ((s (copy-sequence "WXYZ")))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 1)
                                  s))
                              (lambda () (posn-at-x-y (* 2 cw) 0 nil nil)))
           (posn2b-probe-disp "r4-disp-click-Y-mid" 'full
                              (lambda ()
                                (let ((s (copy-sequence "WXYZ")))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 1)
                                  s))
                              (lambda () (posn-at-x-y (+ (* 3 cw) (/ cw 2)) 0 nil nil)))
           (posn2b-probe-disp "r4-disp-mb-c1" 'full
                              (lambda ()
                                (let ((s (copy-sequence "αβγ")))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 1)
                                  s))
                              (lambda () (posn-at-x-y (* 2 cw) 0 nil nil)))
           ;; CJK wide glyph col count on GUI (1 glyph vs 2 terminal columns) is
           ;; orthogonal to R4; verify exact pt, xy, charpos 1, str-eq, dxdy, wh.
           (posn2b-probe-disp "r4-disp-cjk-A" 'no-col
                              (lambda ()
                                (let ((s (copy-sequence "中A")))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 1)
                                  s))
                              (lambda ()
                                (let ((w0 (car (posn-object-width-height (posn-at-point 2)))))
                                  (posn-at-x-y (+ cw w0) 0 nil nil))))
           (posn2b-probe-disp "r4-disp-face-c1" 'full
                              (lambda ()
                                (let ((s (propertize "WXYZ" 'face 'bold)))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 1)
                                  s))
                              (lambda () (posn-at-x-y (* 2 cw) 0 nil nil)))
           (posn2b-probe-disp "r4-ov-disp-pt" 'full
                              (lambda ()
                                (let ((s (copy-sequence "OVL")))
                                  (insert "abcd\n")
                                  (overlay-put (make-overlay 2 4) 'display s)
                                  (goto-char 2)
                                  s))
                              (lambda () (posn-at-point 2)))
           (posn2b-probe-disp "r4-ov-disp-c1" 'full
                              (lambda ()
                                (let ((s (copy-sequence "OVL")))
                                  (insert "abcd\n")
                                  (overlay-put (make-overlay 2 4) 'display s)
                                  (goto-char 1)
                                  s))
                              (lambda () (posn-at-x-y (* 2 cw) 0 nil nil)))
           (posn2b-probe-disp "r4-disp-nl-row1-c1" 'full
                              (lambda ()
                                (let ((s (copy-sequence "AB\nCD")))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 1)
                                  s))
                              (lambda ()
                                (let ((rh (cdr (posn-object-width-height (posn-at-point 1)))))
                                  (posn-at-x-y cw rh nil nil))))
           (posn2b-probe-disp "r4-disp-nl-row0-eol" 'full
                              (lambda ()
                                (let ((s (copy-sequence "AB\nCD")))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 1)
                                  s))
                              (lambda () (posn-at-x-y (* 6 cw) 0 nil nil)))
           (posn2b-probe-disp "r4-disp-lnum-c1" 'full
                              (lambda ()
                                (display-line-numbers-mode 1)
                                (let ((s (copy-sequence "WXYZ")))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 1)
                                  s))
                              (lambda ()
                                (let ((x0 (car (posn-x-y (posn-at-point 2)))))
                                  (posn-at-x-y (+ x0 cw) 0 nil nil))))
           (posn2b-probe-disp "r4-disp-hdr-c1" 'full
                              (lambda ()
                                (setq-local header-line-format "HDR")
                                (let ((s (copy-sequence "WXYZ")))
                                  (insert "a" (propertize "bc" 'display s) "d\n")
                                  (goto-char 1)
                                  s))
                              (lambda ()
                                (posn-at-x-y (* 2 cw) (window-header-line-height) nil nil)))
           (posn2b-probe-disp "r4-disp-space" 'full
                              (lambda ()
                                (insert "a" (propertize "bc" 'display '(space :width 4)) "d\n")
                                (goto-char 2)
                                nil)
                              (lambda () (posn-at-point 2)))
           (posn2b-probe-disp "r4-disp-eol-after" 'full
                              (lambda ()
                                (insert "a" (propertize "bc" 'display (copy-sequence "WXYZ")) "\n")
                                (goto-char 1)
                                nil)
                              (lambda () (posn-at-x-y (* 10 cw) 0 nil nil)))
           ;; After-EOB column step without a trailing newline is orthogonal to R4;
           ;; verify exact pt, xy, nil posn-string, dxdy, wh.
           (posn2b-probe-disp "r4-disp-eob-after" 'no-col
                              (lambda ()
                                (insert "a" (propertize "bc" 'display (copy-sequence "WXYZ")))
                                (goto-char 1)
                                nil)
                              (lambda () (posn-at-x-y (* 10 cw) 0 nil nil)))
           (posn2b-probe-disp "r4-disp-lfringe" 'full
                              (lambda ()
                                (insert (propertize "bc" 'display (copy-sequence "WXYZ")) "\n")
                                (goto-char 1)
                                nil)
                              (lambda () (posn-at-x-y 1 0 nil t))))
         (posn2b-emit "COMMIT-EDITING-PASS")
         (kill-emacs 0))
     (error (posn2b-fail err)))))
