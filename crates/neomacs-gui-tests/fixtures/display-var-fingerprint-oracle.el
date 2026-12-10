;;; display-var-fingerprint-oracle.el --- Attested GUI oracle for DisplayVarFingerprint -*- lexical-binding: t -*-

;; Attested X11 GUI parity suite for per-buffer `DisplayVarFingerprint` (#18859):
;;
;; Part 1: Multi-window granularity (4 cases) verifying that buffer-local,
;; transient `let`, and overridden-default display-var changes match GNU 31.1
;; in both mode-line evaluation counts and visual layout geometry.
;;
;; Part 2: All 4 destructive-mutation hazards (in-place `delete`, `setcdr`,
;; `setcar`, `aset` with NO `setq`, followed by bare `(redisplay)`):
;;   - H1: `remove-from-invisibility-spec` (`delete`, head stays `eq`)
;;   - H2a/H2b: `setcdr` and `setcar` on `face-remapping-alist`
;;   - H3a/H3b: `aset` on `buffer-display-table` and `standard-display-table`
;;   - H4: `setcdr` on `char-property-alias-alist`

(defvar dvf-ml1 0)
(defvar dvf-ml2 0)
(defvar dvf-cft1 0)
(defvar dvf-cft2 0)

(defun dvf-cft-fn1 (_gs &optional _dir)
  (setq dvf-cft1 (1+ dvf-cft1))
  nil)

(defun dvf-cft-fn2 (_gs &optional _dir)
  (setq dvf-cft2 (1+ dvf-cft2))
  nil)

(defun dvf-fill-wrapped-lines (buf prefix)
  (with-current-buffer buf
    (erase-buffer)
    (dotimes (i 20)
      (insert (format "%s-%02d %s\n"
                      prefix i
                      (mapconcat (lambda (c) (make-string 14 c)) "abcdef" " "))))
    (goto-char (point-min))))

(defun dvf-line1-visual-lines (win)
  (with-selected-window win
    (save-excursion
      (goto-char (point-min))
      (let ((eol (line-end-position))
            (n 1))
        (while (and (< (point) eol)
                    (= (vertical-motion 1) 1)
                    (<= (point) eol))
          (setq n (1+ n)))
        n))))

(defun dvf-run ()
  (let ((out (or (getenv "NEOMACS_DVF_ORACLE_RESULT_FILE")
                 (error "NEOMACS_DVF_ORACLE_RESULT_FILE not set")))
        res)
    (scroll-bar-mode -1)
    (set-frame-size (selected-frame) 100 32)
    (sit-for 0.05)

    ;; -----------------------------------------------------------------------
    ;; Part 1: 4 multi-window granularity cases
    ;; -----------------------------------------------------------------------
    (let ((b1 (get-buffer-create "*dvf-b1*"))
          (b2 (get-buffer-create "*dvf-b2*")))
      (dvf-fill-wrapped-lines b1 "B1")
      (dvf-fill-wrapped-lines b2 "B2")
      (switch-to-buffer b1)
      (delete-other-windows)
      (let ((w1 (selected-window))
            (w2 (split-window-right)))
        (set-window-buffer w2 b2)
        (with-current-buffer b1
          (setq-local truncate-lines nil)
          (setq-local word-wrap nil)
          (setq-local mode-line-format
                      '((:eval (progn (setq dvf-ml1 (1+ dvf-ml1)) " B1 ")))))
        (with-current-buffer b2
          (setq-local truncate-lines nil)
          (setq-local word-wrap nil)
          (setq-local mode-line-format
                      '((:eval (progn (setq dvf-ml2 (1+ dvf-ml2)) " B2 ")))))
        (redisplay t)

        ;; MW1: diff-buf local write in b1 must re-layout w1 only (ml1=1, ml2=0).
        (setq dvf-ml1 0 dvf-ml2 0)
        (with-current-buffer b1
          (setq-local truncate-lines t))
        (redisplay)
        (push (list :mw1-diff-buf
                    :ml (list dvf-ml1 dvf-ml2)
                    :vlines (list (dvf-line1-visual-lines w1)
                                  (dvf-line1-visual-lines w2)))
              res)

        ;; Reset b1 to wrapped for MW2.
        (with-current-buffer b1
          (setq-local truncate-lines nil))
        (redisplay t)

        ;; MW2: same-buf local write when both w1 and w2 display b1 -> both update.
        (set-window-buffer w2 b1)
        (redisplay t)
        (setq dvf-ml1 0 dvf-ml2 0)
        (with-current-buffer b1
          (setq-local truncate-lines t))
        (redisplay)
        (push (list :mw2-same-buf
                    :ml (list dvf-ml1 dvf-ml2)
                    :vlines (list (dvf-line1-visual-lines w1)
                                  (dvf-line1-visual-lines w2)))
              res)

        ;; Restore w2 -> b2, wrapped, for MW3.
        (set-window-buffer w2 b2)
        (with-current-buffer b1
          (setq-local truncate-lines nil)
          (setq-local word-wrap nil))
        (with-current-buffer b2
          (setq-local truncate-lines nil)
          (setq-local word-wrap nil))
        (redisplay t)

        ;; MW3a: transient non-watcher `let` on `word-wrap` + `vertical-motion`
        ;; in w1 -> query sees wrapped-by-word, post-unwind `(redisplay)` is a
        ;; no-op on BOTH windows (ml1=0, ml2=0).
        (setq dvf-ml1 0 dvf-ml2 0)
        (let ((vm-ww (with-selected-window w1
                       (save-excursion
                         (goto-char (point-min))
                         (let ((word-wrap t))
                           (list (vertical-motion 1) (point)))))))
          (redisplay)
          (push (list :mw3a-transient-let-word-wrap
                      :vm vm-ww
                      :ml (list dvf-ml1 dvf-ml2))
                res))

        ;; MW3b: transient `let` on `truncate-lines` + `vertical-motion` in w1
        ;; -> query sees truncated line, post-unwind `(redisplay)` leaves w2
        ;; untouched (ml2=0).
        (setq dvf-ml1 0 dvf-ml2 0)
        (let ((vm-tr (with-selected-window w1
                       (save-excursion
                         (goto-char (point-min))
                         (let ((truncate-lines t))
                           (list (vertical-motion 1) (point)))))))
          (redisplay)
          (push (list :mw3b-transient-let-truncate
                      :vm vm-tr
                      :ml (list dvf-ml1 dvf-ml2))
                res))

        ;; MW4: global `setq-default truncate-lines t` when b1 inherits the
        ;; default and b2 has local `nil` -> w1 updates, w2 stays untouched.
        (let ((old-default (default-value 'truncate-lines)))
          (unwind-protect
              (progn
                (with-current-buffer b1
                  (kill-local-variable 'truncate-lines))
                (with-current-buffer b2
                  (setq-local truncate-lines nil))
                (setq-default truncate-lines nil)
                (redisplay t)
                (setq dvf-ml1 0 dvf-ml2 0)
                (setq-default truncate-lines t)
                (redisplay)
                (push (list :mw4-global-with-b2-local
                            :ml (list dvf-ml1 dvf-ml2)
                            :vlines (list (dvf-line1-visual-lines w1)
                                          (dvf-line1-visual-lines w2)))
                      res))
            (setq-default truncate-lines old-default)))))

    ;; -----------------------------------------------------------------------
    ;; Part 2: All 4 destructive-mutation hazards (bare `(redisplay)`, no `setq`)
    ;; -----------------------------------------------------------------------

    ;; H1: `remove-from-invisibility-spec` uses destructive `delete`; the list
    ;; head stays `eq` while the tail changes.
    (let ((b (get-buffer-create "*dvf-h1*")))
      (switch-to-buffer b)
      (delete-other-windows)
      (erase-buffer)
      (insert "aa")
      (insert (propertize "bbbbbbbb" 'invisible 'h1-hide))
      (insert "cc\n")
      (setq-local buffer-invisibility-spec (list 'keep 'h1-hide))
      (goto-char (point-min))
      (let ((eol (line-end-position)))
        (goto-char eol)
        (redisplay t)
        (let* ((x0 (car (posn-x-y (posn-at-point eol))))
               (head buffer-invisibility-spec))
          (remove-from-invisibility-spec 'h1-hide)
          (let ((head-eq (eq head buffer-invisibility-spec)))
            (redisplay)
            (let ((x1 (car (posn-x-y (posn-at-point eol)))))
              (push (list :h1-invis-delete :head-eq head-eq :x0 x0 :x1 x1) res))))))

    ;; H2a: `setcdr` on `face-remapping-alist` entry.
    (let ((b (get-buffer-create "*dvf-h2a*")))
      (switch-to-buffer b)
      (delete-other-windows)
      (erase-buffer)
      (insert "hello world\n")
      (setq-local face-remapping-alist (list (list 'default :height 2.0)))
      (goto-char (point-min))
      (redisplay t)
      (let ((h0 (line-pixel-height)))
        (setcdr (car face-remapping-alist) '(:height 1.0))
        (redisplay)
        (let ((h1 (line-pixel-height)))
          (push (list :h2a-face-remap-setcdr :h0 h0 :h1 h1) res))))

    ;; H2b: `setcar` on `face-remapping-alist` entry.
    (let ((b (get-buffer-create "*dvf-h2b*")))
      (switch-to-buffer b)
      (delete-other-windows)
      (erase-buffer)
      (insert "hello world\n")
      (setq-local face-remapping-alist (list (list 'default :height 2.0)))
      (goto-char (point-min))
      (redisplay t)
      (let ((h0 (line-pixel-height)))
        (setcar (car face-remapping-alist) 'bold)
        (redisplay)
        (let ((h1 (line-pixel-height)))
          (push (list :h2b-face-remap-setcar :h0 h0 :h1 h1) res))))

    ;; H3a: `aset` on `buffer-display-table`.
    (let ((b (get-buffer-create "*dvf-h3a*"))
          (dt (make-display-table)))
      (switch-to-buffer b)
      (delete-other-windows)
      (erase-buffer)
      (insert "ab\n")
      (aset dt ?a (vector ?x ?x ?x ?x))
      (setq-local buffer-display-table dt)
      (goto-char 2)
      (redisplay t)
      (let ((x0 (car (posn-x-y (posn-at-point 2)))))
        (aset dt ?a (vector ?y))
        (redisplay)
        (let ((x1 (car (posn-x-y (posn-at-point 2)))))
          (push (list :h3a-buffer-display-table-aset :x0 x0 :x1 x1) res))))

    ;; H3b: `aset` on `standard-display-table`.
    (let ((b (get-buffer-create "*dvf-h3b*"))
          (dt (make-display-table))
          (old-std standard-display-table))
      (unwind-protect
          (progn
            (switch-to-buffer b)
            (delete-other-windows)
            (erase-buffer)
            (insert "ab\n")
            (setq-local buffer-display-table nil)
            (aset dt ?a (vector ?x ?x ?x ?x))
            (setq standard-display-table dt)
            (goto-char 2)
            (redisplay t)
            (let ((x0 (car (posn-x-y (posn-at-point 2)))))
              (aset dt ?a (vector ?y))
              (redisplay)
              (let ((x1 (car (posn-x-y (posn-at-point 2)))))
                (push (list :h3b-standard-display-table-aset :x0 x0 :x1 x1) res))))
        (setq standard-display-table old-std)))

    ;; H4: `setcdr` on `char-property-alias-alist`.
    (let ((b (get-buffer-create "*dvf-h4*")))
      (switch-to-buffer b)
      (delete-other-windows)
      (erase-buffer)
      (insert (propertize "a" 'alias-a "XXXX" 'alias-b "Y"))
      (insert "b\n")
      (setq-local char-property-alias-alist (list (list 'display 'alias-a)))
      (goto-char 2)
      (redisplay t)
      (let ((x0 (car (posn-x-y (posn-at-point 2)))))
        (setcdr (car char-property-alias-alist) '(alias-b))
        (redisplay)
        (let ((x1 (car (posn-x-y (posn-at-point 2)))))
          (push (list :h4-char-prop-alias-setcdr :x0 x0 :x1 x1) res))))

    ;; -----------------------------------------------------------------------
    ;; Part 3: Review findings F1-F4 parity cases
    ;; -----------------------------------------------------------------------

    ;; F1: Two visible frames (F1 selected showing b1, F2 visible non-selected
    ;; showing b2). Inside `(with-current-buffer b2 (let ((truncate-lines t))
    ;; (redisplay)))`, bare `(redisplay)` must repaint F2 (observable via
    ;; cached `(window-end w2)` without UPDATE=t) and restore on unwind.
    (let* ((f1 (selected-frame))
           (b1 (get-buffer-create "*dvf-f1-a*"))
           (b2 (get-buffer-create "*dvf-f1-b*"))
           (f2 nil))
      (dvf-fill-wrapped-lines b1 "F1A")
      (with-current-buffer b2
        (erase-buffer)
        (dotimes (i 50)
          (insert (format "F1B-%02d %s\n"
                          i
                          (mapconcat (lambda (c) (make-string 14 c)) "abcdef" " "))))
        (goto-char (point-min))
        (setq-local truncate-lines nil))
      (unwind-protect
          (progn
            (select-frame f1)
            (switch-to-buffer b1)
            (delete-other-windows)
            (setq f2 (make-frame '((width . 60) (height . 20) (visibility . t))))
            (let ((w2 (frame-selected-window f2)))
              (set-window-buffer w2 b2)
              (select-frame f1)
              (sit-for 0.05)
              (with-current-buffer b2
                (redisplay t)
                (let ((we0 (window-end w2))
                      we-inside
                      we-after)
                  (let ((truncate-lines t))
                    (redisplay)
                    (setq we-inside (window-end w2)))
                  (redisplay)
                  (setq we-after (window-end w2))
                  (push (list :f1-two-frame-let
                              :grew (> we-inside we0)
                              :restored (= we-after we0))
                        res)))))
        (when (frame-live-p f2)
          (delete-frame f2))
        (select-frame f1)))

    ;; F2: >4 KB `wrap-prefix` exceeds fingerprint string cap (`Uncacheable`
    ;; for layout caches), yet bare idle `(redisplay)` must still skip
    ;; without passing `t` (all windows) to `pre-redisplay-function` or
    ;; re-evaluating mode-line `:eval` spuriously.
    (let ((b1 (get-buffer-create "*dvf-f2-a*"))
          (b2 (get-buffer-create "*dvf-f2-b*"))
          (pre-count 0)
          (ml-count 0))
      (switch-to-buffer b1)
      (delete-other-windows)
      (erase-buffer)
      (insert "hello world\n")
      (setq-local wrap-prefix (make-string 5000 ?x))
      (setq-local mode-line-format
                  '((:eval (progn (setq dvf-ml1 (1+ dvf-ml1)) " F2 "))))
      (let ((w2 (split-window-right)))
        (set-window-buffer w2 b2)
        (with-current-buffer b2
          (erase-buffer)
          (insert "second window\n"))
        (redisplay t)
        ;; Drain any pending asynchronous window-system work (e.g. X11/GTK
        ;; ConfigureNotify / Expose / size-allocate after F1's `delete-frame'
        ;; or `split-window-right' above) until two consecutive bare
        ;; `(redisplay)' calls are provably idle on both GNU Emacs 31.1 and
        ;; Neomacs (`pre-redisplay-functions' called once for the selected
        ;; window only, not `REDISPLAY_SOME' / all windows, and `dvf-ml1' = 0).
        ;; If idle skip itself were broken, the cap exits and the measured pair
        ;; below still observes the non-idle counts.
        (let ((consecutive-idle 0)
              (attempts 0)
              (probe-pre 0))
          (let ((probe-hook (lambda (_win) (setq probe-pre (1+ probe-pre)))))
            (unwind-protect
                (progn
                  (add-hook 'pre-redisplay-functions probe-hook)
                  (while (and (< consecutive-idle 2) (< attempts 20))
                    (setq attempts (1+ attempts))
                    (sit-for 0.02)
                    (setq dvf-ml1 0
                          probe-pre 0)
                    (redisplay)
                    (if (and (= probe-pre 1) (= dvf-ml1 0))
                        (setq consecutive-idle (1+ consecutive-idle))
                      (setq consecutive-idle 0))))
              (remove-hook 'pre-redisplay-functions probe-hook))))
        (setq dvf-ml1 0)
        (let ((hook (lambda (_win) (setq pre-count (1+ pre-count)))))
          (unwind-protect
              (progn
                (add-hook 'pre-redisplay-functions hook)
                (redisplay)
                (redisplay)
                (setq ml-count dvf-ml1)
                (push (list :f2-large-wrap-prefix-idle-skip
                            :pre-count pre-count
                            :ml-count ml-count)
                      res))
            (remove-hook 'pre-redisplay-functions hook)))))

    ;; F3: `set-char-table-range` on `composition-function-table` invalidates
    ;; `AutomaticCompositionKey` + `DisplayVarFingerprint` (`CharTableIdentityAndTick`)
    ;; + `RetainedCompositionAdvances` so the updated rule function runs.
    (let ((b (get-buffer-create "*dvf-f3*"))
          (old-cft composition-function-table))
      (unwind-protect
          (progn
            (switch-to-buffer b)
            (delete-other-windows)
            (erase-buffer)
            (insert "a\u0301b\n")
            (setq dvf-cft1 0 dvf-cft2 0)
            (let ((ct (make-char-table 'composition-function-table)))
              (set-char-table-range ct #x0301
                (list (vector "\\c.\\c^+" 1 'dvf-cft-fn1)))
              (setq composition-function-table ct)
              (redisplay t)
              (let ((c1-init (> dvf-cft1 0)))
                (setq dvf-cft1 0 dvf-cft2 0)
                (set-char-table-range ct #x0301
                  (list (vector "\\c.\\c^+" 1 'dvf-cft-fn2)))
                (force-window-update)
                (redisplay)
                (push (list :f3-composition-function-table-range
                            :c1-init c1-init
                            :c2-after-range-edit (> dvf-cft2 0))
                      res))))
        (setq composition-function-table old-cft)))

    ;; F4: Attested GNU 31.1 `set-buffer-redisplay` (`src/xdisp.c:922-931`)
    ;; contract for `(setq-default header-line-format ...)`: marks only
    ;; `current-buffer` (so calling it from buffer A does not re-evaluate
    ;; window 2 showing buffer B until `(force-mode-line-update t)` or calling
    ;; it with buffer B current).
    (let ((b1 (get-buffer-create "*dvf-f4-a*"))
          (b2 (get-buffer-create "*dvf-f4-b*"))
          (old-default (default-value 'header-line-format)))
      (unwind-protect
          (progn
            (setq-default header-line-format "INIT-HL")
            (switch-to-buffer b1)
            (delete-other-windows)
            (let ((w2 (split-window-right)))
              (set-window-buffer w2 b2)
              (with-current-buffer b1
                (erase-buffer)
                (insert "buf A\n")
                (setq-local header-line-format "LOCAL-A"))
              (with-current-buffer b2
                (erase-buffer)
                (insert "buf B\n")
                (kill-local-variable 'header-line-format))
              (redisplay t)
              (setq dvf-ml2 0)
              (with-current-buffer b1
                (setq-default header-line-format
                              '((:eval (progn (setq dvf-ml2 (1+ dvf-ml2))
                                              " GLOBAL-1 ")))))
              (redisplay)
              (let ((c1 dvf-ml2))
                (setq dvf-ml2 0)
                (force-mode-line-update t)
                (redisplay)
                (let ((c2 dvf-ml2))
                  (setq dvf-ml2 0)
                  (with-current-buffer b2
                    (setq-default header-line-format
                                  '((:eval (progn (setq dvf-ml2 (1+ dvf-ml2))
                                                  " GLOBAL-3 ")))))
                  (redisplay)
                  (push (list :f4-setq-default-header-line
                              :from-b1 c1
                              :after-force-all c2
                              :from-b2 dvf-ml2)
                        res)))))
        (setq-default header-line-format old-default)))

    ;; H5: Attested GNU 31.1 contract for in-place `setcar` on `mode-line-format`
    ;; (`src/data.c:695-711` sets no redisplay/mode-line flag, so bare
    ;; `(redisplay)` hits GNU's idle optimization without re-evaluating
    ;; `mode-line-format` until `(force-mode-line-update)` raises the flag).
    (let ((b (get-buffer-create "*dvf-h5*")))
      (switch-to-buffer b)
      (delete-other-windows)
      (erase-buffer)
      (insert "hello world\n")
      (goto-char (point-min))
      (setq-local mode-line-format
                  (list '(:eval (progn (setq dvf-ml1 (1+ dvf-ml1)) " ML-A "))))
      (redisplay t)
      (setq dvf-ml1 0)
      (setcar mode-line-format
              '(:eval (progn (setq dvf-ml1 (1+ dvf-ml1)) " ML-B ")))
      (redisplay)
      (let ((after-plain dvf-ml1))
        (setq dvf-ml1 0)
        (force-mode-line-update)
        (redisplay)
        (push (list :h5-mode-line-format-setcar
                    :after-plain after-plain
                    :after-force dvf-ml1
                    :formatted (format-mode-line mode-line-format))
              res)))

    (with-temp-file out
      (insert (format "%S\nDVF-ORACLE-PASS\n" (nreverse res)))))
  (kill-emacs 0))

(add-hook 'emacs-startup-hook #'dvf-run)
