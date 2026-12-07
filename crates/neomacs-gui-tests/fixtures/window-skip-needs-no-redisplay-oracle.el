;;; window-skip-needs-no-redisplay-oracle.el --- Attested GUI oracle for GNU needs_no_redisplay window skip -*- lexical-binding: t -*-

;; Attested X11 GUI parity suite for GNU `needs_no_redisplay(w)`
;; (`src/xdisp.c:14213-14231, 20479`), covering F4 (`setq-default
;; header-line-format` / `tab-line-format` nil <-> (:eval ...)) and
;; multi-window skip/wake invariants:
;;   1. `hl-nil-to-eval-from-b1`: `setq-default header-line-format` nil -> (:eval ...)
;;      with b1 current skips w2 (`:hl (1 0) :ml (1 0)`), while live geometry
;;      queries on w2 still report the live header-line height (`window.h:1030`).
;;   2. `hl-after-force-all`: `(force-mode-line-update t)` wakes w2 (`:hl (1 1) :ml (1 1)`).
;;   3. `hl-eval-to-nil-from-b1`: `setq-default header-line-format` (:eval ...) -> nil
;;      with b1 current skips w2 (`:hl (0 0) :ml (1 0)`).
;;   4. `tl-nil-to-eval-from-b1`: `setq-default tab-line-format` nil -> (:eval ...)
;;      with b1 current skips w2 (`:tl (1 0) :ml (1 0)`).
;;   5. `hl-local-in-b2`: `setq-local header-line-format` in b2 updates w2 only.
;;   6. `hl-default-nil-to-eval-b1-local-nil`: b1 has local nil, b2 inherits
;;      default; `setq-default header-line-format` from b1 skips w2.
;;   7. `after-edit-b2`: subsequent edit in b2 wakes w2 and evaluates its
;;      newly inherited header-line and mode-line (`:hl (0 1) :ml (0 1)`).
;;   8. `truncate-lines-default-from-b1`: both inherit default `truncate-lines`;
;;      `setq-default truncate-lines t` from b1 skips w2 (`:ml (1 0)`).
;;   9. `face-attr-updates-both`: `(set-face-attribute ...)` sets `f->face_change`
;;      and updates both windows (`:ml (1 1)`).
;;  10. `sibling-eval-wakes-w2`: w1's header-line `:eval` calls
;;      `(force-mode-line-update t)` mid-pass; w2 must wake up in the same pass.
;;  11. `wake-cursor-type`: `(set-window-cursor-type w2 'bar)` wakes skipped w2,
;;      evaluates its pending header-line & mode-line, and repaints its cursor
;;      shape/width (`window-cursor-info`).
;;  12. `wake-window-point`: `(set-window-point w2 ...)` wakes skipped w2.
;;  13. `wake-window-start`: `(set-window-start w2 ...)` wakes skipped w2.
;;  14. `wake-window-hscroll`: `(set-window-hscroll w2 4)` wakes skipped w2.
;;  15. `wake-resize`: `(enlarge-window-horizontally 4)` wakes both windows.
;;  16. `wake-select-window`: `(select-window w2)` wakes both windows.
;;  17. `wake-overlay`: overlay change in b2 wakes skipped w2.
;;  18. `wake-text-prop`: text-property change in b2 wakes skipped w2.
;;  19. `wake-narrow`: narrowing b2 via `w2` wakes skipped w2 and updates end/pt.
;;  20. `wake-modified-flag`: `(set-buffer-modified-p t)` in b2 wakes skipped w2.
;;  21. `wake-start-kbd-macro`: `(start-kbd-macro nil)` raises global mode-line
;;      obligation (GNU `macros.c:64`) and wakes both windows.
;;  22. `wake-end-kbd-macro`: `(end-kbd-macro)` raises global mode-line
;;      obligation (GNU `macros.c:129`) and wakes both windows.
;;  23. `wake-recursive-edit`: `(recursive-edit)` entry and exit raise global
;;      mode-line obligation (GNU `keyboard.c:822,843`) and wake both windows.
;;  24. `wake-default-proc-filter`: default process filter output into another
;;      buffer raises global mode-line obligation (GNU `process.c:6395`) and
;;      wakes both windows.
;;  25. `wake-identical-overlay-rebuild`: recreating an identical overlay in b2
;;      still bumps overlay modiff / `bset_redisplay` (GNU `buffer.c:3681`) and
;;      wakes skipped w2.
;;  26. `hl-default-from-hidden-buffer`: `setq-default header-line-format` from
;;      a temporary/hidden buffer marks only that hidden buffer (`Fset_buffer_redisplay`
;;      marks `current_buffer`), so neither displayed window w1 nor w2 evaluates
;;      its header-line or mode-line on `(redisplay)` (`#20129`).
;;  27. `zero-chrome-multi-line-hl`: zero-chrome multi-line w2 (`mode-line-format`,
;;      `header-line-format`, `tab-line-format` all nil) clears `chrome_dirty` on
;;      layout and skips when b1 sets default `header-line-format` (`LOCAL-ISSUES:1463`).
;;  28. `zero-chrome-empty-hl`: zero-chrome empty buffer in w2 (1 body row, 0 chrome
;;      rows) is retained and skips when b1 sets default `header-line-format`.
;;  29. `zero-chrome-one-row-tall-when`: 1-row-tall zero-chrome w2 with a display
;;      `(when ...)` property is retained and skips `(when ...)` + header `:eval`
;;      when b1 sets default `header-line-format`.
;;  30. `zero-chrome-first-sibling-force-update`: zero-chrome w1 FIRST in window
;;      order renders clean, then later sibling w2's header `:eval` calls
;;      `(force-mode-line-update t)` once mid-pass; GNU `mark_window_display_accurate`
;;      clears w1's `update_mode_line` at commit, so the next idle `(redisplay)`
;;      evaluates zero forms on both w1 and w2.

(defvar wskip-hl1 0)
(defvar wskip-hl2 0)
(defvar wskip-tl1 0)
(defvar wskip-tl2 0)
(defvar wskip-ml1 0)
(defvar wskip-ml2 0)
(defvar wskip-wh1 0)
(defvar wskip-wh2 0)
(defvar wskip-wake-once nil)
(defvar wskip-fire-once nil)

(defun wskip-reset-counts ()
  (setq wskip-hl1 0
        wskip-hl2 0
        wskip-tl1 0
        wskip-tl2 0
        wskip-ml1 0
        wskip-ml2 0))

(defun wskip-fill (buf prefix)
  (with-current-buffer buf
    (erase-buffer)
    (dotimes (i 12)
      (insert (format "%s-%02d %s\n" prefix i (make-string 90 ?x))))
    (goto-char (point-min))))

(defun wskip-run ()
  (let ((out (or (getenv "NEOMACS_WSKIP_ORACLE_RESULT_FILE")
                 (error "NEOMACS_WSKIP_ORACLE_RESULT_FILE not set")))
        (old-hl (default-value 'header-line-format))
        (old-tl (default-value 'tab-line-format))
        (old-tr (default-value 'truncate-lines))
        res)
    (unwind-protect
        (progn
          (scroll-bar-mode -1)
          (set-frame-size (selected-frame) 100 30)
          (sit-for 0.05)
          (let ((b1 (get-buffer-create "*wskip-b1*"))
                (b2 (get-buffer-create "*wskip-b2*")))
            (wskip-fill b1 "B1")
            (wskip-fill b2 "B2")
            (switch-to-buffer b1)
            (delete-other-windows)
            (let ((w1 (selected-window))
                  (w2 (split-window-right)))
              (set-window-buffer w2 b2)
              (with-current-buffer b1
                (kill-local-variable 'header-line-format)
                (kill-local-variable 'tab-line-format)
                (kill-local-variable 'truncate-lines)
                (setq-local mode-line-format
                            '((:eval (progn (setq wskip-ml1 (1+ wskip-ml1)) " M1 ")))))
              (with-current-buffer b2
                (kill-local-variable 'header-line-format)
                (kill-local-variable 'tab-line-format)
                (kill-local-variable 'truncate-lines)
                (setq-local mode-line-format
                            '((:eval (progn (setq wskip-ml2 (1+ wskip-ml2)) " M2 ")))))
              (setq-default header-line-format nil)
              (setq-default tab-line-format nil)
              (setq-default truncate-lines nil)
              (redisplay t)

              ;; Case 1: header-line-format nil -> (:eval ...) from b1
              (let ((bh2-before (window-body-height w2 t)))
                (wskip-reset-counts)
                (with-current-buffer b1
                  (setq-default header-line-format
                                '((:eval (progn
                                           (if (eq (current-buffer) (get-buffer "*wskip-b1*"))
                                               (setq wskip-hl1 (1+ wskip-hl1))
                                             (setq wskip-hl2 (1+ wskip-hl2)))
                                           " HL ")))))
                (redisplay)
                (push (list :hl-nil-to-eval-from-b1
                            :hl (list wskip-hl1 wskip-hl2)
                            :ml (list wskip-ml1 wskip-ml2)
                            :hh (list (window-header-line-height w1)
                                      (window-header-line-height w2))
                            :bh2-shrank (< (window-body-height w2 t) bh2-before))
                      res))

              ;; Case 2: (force-mode-line-update t) wakes both windows
              (wskip-reset-counts)
              (force-mode-line-update t)
              (redisplay)
              (push (list :hl-after-force-all
                          :hl (list wskip-hl1 wskip-hl2)
                          :ml (list wskip-ml1 wskip-ml2))
                    res)

              ;; Case 3: header-line-format (:eval ...) -> nil from b1
              (wskip-reset-counts)
              (with-current-buffer b1
                (setq-default header-line-format nil))
              (redisplay)
              (push (list :hl-eval-to-nil-from-b1
                          :hl (list wskip-hl1 wskip-hl2)
                          :ml (list wskip-ml1 wskip-ml2)
                          :hh (list (window-header-line-height w1)
                                    (window-header-line-height w2)))
                    res)

              ;; Reset both windows to clean baseline
              (force-mode-line-update t)
              (redisplay t)

              ;; Case 4: tab-line-format nil -> (:eval ...) from b1
              (wskip-reset-counts)
              (with-current-buffer b1
                (setq-default tab-line-format
                              '((:eval (progn
                                         (if (eq (current-buffer) (get-buffer "*wskip-b1*"))
                                             (setq wskip-tl1 (1+ wskip-tl1))
                                           (setq wskip-tl2 (1+ wskip-tl2)))
                                         " TL ")))))
              (redisplay)
              (push (list :tl-nil-to-eval-from-b1
                          :tl (list wskip-tl1 wskip-tl2)
                          :ml (list wskip-ml1 wskip-ml2)
                          :th (list (window-tab-line-height w1)
                                    (window-tab-line-height w2)))
                    res)

              ;; Clean up tab-line-format
              (setq-default tab-line-format nil)
              (force-mode-line-update t)
              (redisplay t)

              ;; Case 5: buffer-local header-line-format nil -> (:eval ...) in b2
              (wskip-reset-counts)
              (with-current-buffer b2
                (setq-local header-line-format
                            '((:eval (progn (setq wskip-hl2 (1+ wskip-hl2)) " HL2 ")))))
              (redisplay)
              (push (list :hl-local-in-b2
                          :hl (list wskip-hl1 wskip-hl2)
                          :ml (list wskip-ml1 wskip-ml2)
                          :hh (list (window-header-line-height w1)
                                    (window-header-line-height w2)))
                    res)

              ;; Case 6: b1 local nil, b2 inherits default; setq-default from b1
              (with-current-buffer b1
                (setq-local header-line-format nil))
              (with-current-buffer b2
                (kill-local-variable 'header-line-format))
              (setq-default header-line-format nil)
              (force-mode-line-update t)
              (redisplay t)
              (wskip-reset-counts)
              (with-current-buffer b1
                (setq-default header-line-format
                              '((:eval (progn
                                         (if (eq (current-buffer) (get-buffer "*wskip-b1*"))
                                             (setq wskip-hl1 (1+ wskip-hl1))
                                           (setq wskip-hl2 (1+ wskip-hl2)))
                                         " HL ")))))
              (redisplay)
              (push (list :hl-default-nil-to-eval-b1-local-nil
                          :hl (list wskip-hl1 wskip-hl2)
                          :ml (list wskip-ml1 wskip-ml2)
                          :hh (list (window-header-line-height w1)
                                    (window-header-line-height w2)))
                    res)

              ;; Case 7: subsequent edit in b2 wakes w2 and evaluates newly inherited HL
              (wskip-reset-counts)
              (with-current-buffer b2
                (save-excursion
                  (goto-char (point-min))
                  (insert "Z")))
              (redisplay)
              (push (list :after-edit-b2
                          :hl (list wskip-hl1 wskip-hl2)
                          :ml (list wskip-ml1 wskip-ml2))
                    res)

              ;; Case 8: both inherit default truncate-lines; setq-default from b1 skips w2
              (with-current-buffer b1 (kill-local-variable 'header-line-format))
              (with-current-buffer b2 (kill-local-variable 'header-line-format))
              (setq-default header-line-format nil)
              (setq-default truncate-lines nil)
              (force-mode-line-update t)
              (redisplay t)
              (let ((we2-before (window-end w2)))
                (wskip-reset-counts)
                (with-current-buffer b1
                  (setq-default truncate-lines t))
                (redisplay)
                (push (list :truncate-lines-default-from-b1
                            :ml (list wskip-ml1 wskip-ml2)
                            :we2-changed (/= we2-before (window-end w2)))
                      res))

              ;; Case 9: set-face-attribute wakes both windows
              (setq-default truncate-lines nil)
              (force-mode-line-update t)
              (redisplay t)
              (wskip-reset-counts)
              (set-face-attribute 'default nil :slant 'italic)
              (redisplay)
              (push (list :face-attr-updates-both
                          :ml (list wskip-ml1 wskip-ml2))
                    res)
              (set-face-attribute 'default nil :slant 'normal)
              (redisplay t)

              ;; Case 10: sibling w1 :eval calls (force-mode-line-update t) mid-pass -> w2 wakes
              (setq-default header-line-format nil)
              (force-mode-line-update t)
              (redisplay t)
              (wskip-reset-counts)
              (setq wskip-wake-once t)
              (with-current-buffer b1
                (setq-default header-line-format
                              '((:eval (progn
                                         (if (eq (current-buffer) (get-buffer "*wskip-b1*"))
                                             (progn
                                               (setq wskip-hl1 (1+ wskip-hl1))
                                               (when wskip-wake-once
                                                 (setq wskip-wake-once nil)
                                                 (force-mode-line-update t)))
                                           (setq wskip-hl2 (1+ wskip-hl2)))
                                         " HLW ")))))
              (redisplay)
              (push (list :sibling-eval-wakes-w2
                          :hl (list wskip-hl1 wskip-hl2)
                          :ml (list wskip-ml1 wskip-ml2))
                    res)

              ;; Helper: arm a pending default header-line-format from b1 so w2
              ;; skips cleanly, ready to verify each wake stimulus below.
              (let ((arm-skip
                     (lambda ()
                       (select-window w1)
                       (set-window-start w2 (with-current-buffer b2 (point-min)))
                       (set-window-point w2 (with-current-buffer b2 (point-min)))
                       (with-current-buffer b1 (kill-local-variable 'header-line-format))
                       (with-current-buffer b2 (kill-local-variable 'header-line-format))
                       (setq-default header-line-format nil)
                       (force-mode-line-update t)
                       (redisplay t)
                       (wskip-reset-counts)
                       (with-current-buffer b1
                         (setq-default header-line-format
                                       '((:eval (progn
                                                  (if (eq (current-buffer)
                                                          (get-buffer "*wskip-b1*"))
                                                      (setq wskip-hl1 (1+ wskip-hl1))
                                                    (setq wskip-hl2 (1+ wskip-hl2)))
                                                  " HLW2 ")))))
                       (redisplay)
                       (unless (and (= wskip-hl1 1) (= wskip-hl2 0))
                         (error "arm-skip did not skip w2: hl=(%s %s)"
                                wskip-hl1 wskip-hl2))
                       (wskip-reset-counts))))

                ;; Case 11: set-window-cursor-type on w2 wakes w2 and updates cursor info
                (set-window-cursor-type w2 t)
                (funcall arm-skip)
                (let ((before (window-cursor-info w2)))
                  (set-window-cursor-type w2 'bar)
                  (redisplay)
                  (let ((after (window-cursor-info w2)))
                    (push (list :wake-cursor-type
                                :hl (list wskip-hl1 wskip-hl2)
                                :ml (list wskip-ml1 wskip-ml2)
                                :before-type (and before (aref before 0))
                                :after-type (and after (aref after 0))
                                :before-w (and before (aref before 3))
                                :after-w (and after (aref after 3)))
                          res)))
                (set-window-cursor-type w2 t)

                ;; Case 12: set-window-point on w2 wakes w2
                (funcall arm-skip)
                (set-window-point w2 (+ (window-point w2) 5))
                (redisplay)
                (push (list :wake-window-point
                            :hl (list wskip-hl1 wskip-hl2)
                            :ml (list wskip-ml1 wskip-ml2)
                            :pt (window-point w2))
                      res)
                (set-window-point w2 (with-current-buffer b2 (point-min)))

                ;; Case 13: set-window-start on w2 wakes w2
                (funcall arm-skip)
                (let ((line2 (with-current-buffer b2
                               (save-excursion
                                 (goto-char (point-min))
                                 (forward-line 1)
                                 (point)))))
                  (set-window-start w2 line2)
                  (redisplay)
                  (push (list :wake-window-start
                              :hl (list wskip-hl1 wskip-hl2)
                              :ml (list wskip-ml1 wskip-ml2)
                              :start (window-start w2))
                        res))
                (set-window-start w2 (with-current-buffer b2 (point-min)))

                ;; Case 14: set-window-hscroll on w2 wakes w2
                (with-current-buffer b2 (setq-local truncate-lines t))
                (funcall arm-skip)
                (set-window-hscroll w2 4)
                (redisplay)
                (push (list :wake-window-hscroll
                            :hl (list wskip-hl1 wskip-hl2)
                            :ml (list wskip-ml1 wskip-ml2)
                            :hscroll (window-hscroll w2))
                      res)
                (set-window-hscroll w2 0)
                (with-current-buffer b2 (setq-local truncate-lines nil))

                ;; Case 15: window resize wakes both windows
                (funcall arm-skip)
                (enlarge-window-horizontally 4)
                (redisplay)
                (push (list :wake-resize
                            :hl (list wskip-hl1 wskip-hl2)
                            :ml (list wskip-ml1 wskip-ml2))
                      res)
                (shrink-window-horizontally 4)

                ;; Case 16: select-window w2 wakes both windows
                (funcall arm-skip)
                (select-window w2)
                (redisplay)
                (push (list :wake-select-window
                            :hl (list wskip-hl1 wskip-hl2)
                            :ml (list wskip-ml1 wskip-ml2))
                      res)
                (select-window w1)

                ;; Case 17: overlay change in b2 wakes w2
                (funcall arm-skip)
                (let ((ov (with-current-buffer b2 (make-overlay 1 6))))
                  (overlay-put ov 'face 'bold)
                  (redisplay)
                  (push (list :wake-overlay
                              :hl (list wskip-hl1 wskip-hl2)
                              :ml (list wskip-ml1 wskip-ml2))
                        res)
                  (delete-overlay ov))

                ;; Case 18: text-property change in b2 wakes w2
                (funcall arm-skip)
                (with-current-buffer b2
                  (let ((inhibit-modification-hooks t))
                    (put-text-property 1 6 'face 'italic)))
                (redisplay)
                (push (list :wake-text-prop
                            :hl (list wskip-hl1 wskip-hl2)
                            :ml (list wskip-ml1 wskip-ml2))
                      res)

                ;; Case 19: narrowing b2 via w2 wakes w2 and updates window-end/pt
                (funcall arm-skip)
                (with-selected-window w2
                  (narrow-to-region 10 40))
                (redisplay)
                (push (list :wake-narrow
                            :hl2 wskip-hl2
                            :ml2 wskip-ml2
                            :end (window-end w2)
                            :pt (window-point w2))
                      res)
                (with-current-buffer b2 (widen))

                ;; Case 20: modified-flag flip in b2 wakes w2
                (with-current-buffer b2 (set-buffer-modified-p nil))
                (funcall arm-skip)
                (with-current-buffer b2 (set-buffer-modified-p t))
                (redisplay)
                (push (list :wake-modified-flag
                            :hl2 wskip-hl2
                            :ml2 wskip-ml2)
                      res)

                ;; Case 21: start-kbd-macro wakes both windows (GNU macros.c:64)
                (funcall arm-skip)
                (start-kbd-macro nil)
                (redisplay)
                (push (list :wake-start-kbd-macro
                            :hl (list wskip-hl1 wskip-hl2)
                            :ml (list wskip-ml1 wskip-ml2))
                      res)

                ;; Case 22: end-kbd-macro wakes both windows (GNU macros.c:129)
                (funcall arm-skip)
                (end-kbd-macro)
                (redisplay)
                (push (list :wake-end-kbd-macro
                            :hl (list wskip-hl1 wskip-hl2)
                            :ml (list wskip-ml1 wskip-ml2))
                      res)

                ;; Case 23: recursive-edit entry and exit wake both windows (GNU keyboard.c:822,843)
                (funcall arm-skip)
                (let (entry-obs)
                  (run-at-time 0.05 nil
                               (lambda ()
                                 (redisplay)
                                 (setq entry-obs
                                       (list :hl-woke (> wskip-hl2 0)
                                             :ml-woke (> wskip-ml2 0)))
                                 (funcall arm-skip)
                                 (exit-recursive-edit)))
                  (recursive-edit)
                  (redisplay)
                  (push (list :wake-recursive-edit
                              :entry entry-obs
                              :exit (list :hl (list wskip-hl1 wskip-hl2)
                                          :ml (list wskip-ml1 wskip-ml2)))
                        res))

                ;; Case 24: default process filter output wakes both windows (GNU process.c:6395)
                (funcall arm-skip)
                (let* ((pb (get-buffer-create "*wskip-proc*"))
                       (proc (start-process "wskip-echo" pb "sh" "-c"
                                            "printf 'hello-from-proc\\n'")))
                  (set-process-query-on-exit-flag proc nil)
                  (while (process-live-p proc)
                    (accept-process-output proc 0.2))
                  (accept-process-output proc 0.05)
                  (redisplay)
                  (push (list :wake-default-proc-filter
                              :hl (list wskip-hl1 wskip-hl2)
                              :ml (list wskip-ml1 wskip-ml2))
                        res))

                ;; Case 25: identical overlay rebuild in b2 wakes skipped w2 (GNU buffer.c:3681)
                (with-current-buffer b2
                  (let ((ov (make-overlay 1 6)))
                    (overlay-put ov 'face 'bold)))
                (funcall arm-skip)
                (with-current-buffer b2
                  (remove-overlays 1 6)
                  (let ((ov (make-overlay 1 6)))
                    (overlay-put ov 'face 'bold)))
                (redisplay)
                (push (list :wake-identical-overlay-rebuild
                            :hl (list wskip-hl1 wskip-hl2)
                            :ml (list wskip-ml1 wskip-ml2))
                      res)
                (with-current-buffer b2
                  (remove-overlays 1 6))

                ;; Case 26: setq-default header-line-format from a hidden/unselected
                ;; buffer marks only that hidden buffer (GNU `Fset_buffer_redisplay`),
                ;; so neither w1 nor w2 evaluates its header-line or mode-line (#20129).
                (setq-default header-line-format nil)
                (force-mode-line-update t)
                (redisplay t)
                (wskip-reset-counts)
                (with-temp-buffer
                  (setq-default header-line-format
                                '((:eval (progn
                                           (if (eq (current-buffer) (get-buffer "*wskip-b1*"))
                                               (setq wskip-hl1 (1+ wskip-hl1))
                                             (setq wskip-hl2 (1+ wskip-hl2)))
                                           " HL-HIDDEN ")))))
                (redisplay)
                (push (list :hl-default-from-hidden-buffer
                            :hl (list wskip-hl1 wskip-hl2)
                            :ml (list wskip-ml1 wskip-ml2)
                            :hh (list (window-header-line-height w1)
                                      (window-header-line-height w2)))
                      res)

                ;; Case 27: zero-chrome multi-line w2 (mode-line-format nil,
                ;; header-line-format nil, tab-line-format nil) must still skip
                ;; when b1 sets default header-line-format (LOCAL-ISSUES:1463).
                (let ((old-ml (default-value 'mode-line-format)))
                  (unwind-protect
                      (progn
                        (with-current-buffer b1
                          (kill-local-variable 'mode-line-format)
                          (kill-local-variable 'header-line-format)
                          (kill-local-variable 'tab-line-format))
                        (with-current-buffer b2
                          (kill-local-variable 'mode-line-format)
                          (kill-local-variable 'header-line-format)
                          (kill-local-variable 'tab-line-format))
                        (setq-default mode-line-format nil)
                        (setq-default header-line-format nil)
                        (setq-default tab-line-format nil)
                        (force-mode-line-update t)
                        (redisplay t)
                        (wskip-reset-counts)
                        (with-current-buffer b1
                          (setq-default header-line-format
                                        '((:eval (progn
                                                   (if (eq (current-buffer)
                                                           (get-buffer "*wskip-b1*"))
                                                       (setq wskip-hl1 (1+ wskip-hl1))
                                                     (setq wskip-hl2 (1+ wskip-hl2)))
                                                   " HL-ZC ")))))
                        (redisplay)
                        (push (list :zero-chrome-multi-line-hl
                                    :hl (list wskip-hl1 wskip-hl2))
                              res)

                        ;; Case 28: zero-chrome empty buffer in w2 (1 body row,
                        ;; 0 chrome rows) must still retain & skip on setq-default HL.
                        (setq-default header-line-format nil)
                        (with-current-buffer b2 (erase-buffer))
                        (force-mode-line-update t)
                        (redisplay t)
                        (wskip-reset-counts)
                        (with-current-buffer b1
                          (setq-default header-line-format
                                        '((:eval (progn
                                                   (if (eq (current-buffer)
                                                           (get-buffer "*wskip-b1*"))
                                                       (setq wskip-hl1 (1+ wskip-hl1))
                                                     (setq wskip-hl2 (1+ wskip-hl2)))
                                                   " HL-EMPTY ")))))
                        (redisplay)
                        (push (list :zero-chrome-empty-hl
                                    :hl (list wskip-hl1 wskip-hl2))
                              res)

                        ;; Case 29: 1-row-tall zero-chrome w2 with display (when ...)
                        ;; must still retain & skip on setq-default HL from b1.
                        (let ((window-min-height 1))
                          (setq wskip-wh2 0)
                          (setq-default header-line-format nil)
                          (with-current-buffer b2
                            (erase-buffer)
                            (insert "ab\ncd\nef\n")
                            (goto-char (point-min))
                            (put-text-property
                             1 3 'display
                             '(when (progn (setq wskip-wh2 (1+ wskip-wh2)) t) . "XX")))
                          (select-window w1)
                          (delete-other-windows)
                          (let ((w2-1r (split-window-below -1)))
                            (set-window-buffer w2-1r b2)
                            (force-mode-line-update t)
                            (redisplay t)
                            (wskip-reset-counts)
                            (setq wskip-wh2 0)
                            (with-current-buffer b1
                              (setq-default header-line-format
                                            '((:eval (progn
                                                       (if (eq (current-buffer)
                                                               (get-buffer "*wskip-b1*"))
                                                           (setq wskip-hl1 (1+ wskip-hl1))
                                                         (setq wskip-hl2 (1+ wskip-hl2)))
                                                       " HL-1R ")))))
                            (redisplay)
                            (push (list :zero-chrome-one-row-tall-when
                                        :w2-h (window-body-height w2-1r)
                                        :hl (list wskip-hl1 wskip-hl2)
                                        :wh2 wskip-wh2)
                                  res)))

                        ;; Case 30: zero-chrome w1 FIRST in window order renders
                        ;; while clean, then later sibling w2's header `:eval`
                        ;; calls `(force-mode-line-update t)` once mid-pass.
                        ;; GNU `mark_window_display_accurate(root, true)`
                        ;; (`src/xdisp.c:18013-18024, 18371`) clears
                        ;; `update_mode_line` for every leaf at commit, so the
                        ;; next idle `(redisplay)` must not re-evaluate w1 or w2.
                        (let ((wskip-wh1 0)
                              (wskip-fire-once nil))
                          (select-window w1)
                          (delete-other-windows)
                          (setq w2 (split-window-right))
                          (set-window-buffer w1 b1)
                          (set-window-buffer w2 b2)
                          (setq-default header-line-format nil)
                          (setq-default mode-line-format nil)
                          (setq-default tab-line-format nil)
                          (with-current-buffer b1
                            (setq-local mode-line-format nil)
                            (setq-local header-line-format nil)
                            (setq-local tab-line-format nil)
                            (erase-buffer)
                            (insert "w1-zero-chrome\nline-2\n")
                            (goto-char (point-min))
                            (put-text-property
                             1 3 'display
                             `(when (progn (setq wskip-wh1 (1+ wskip-wh1)) t) . "W1")))
                          (with-current-buffer b2
                            (setq-local mode-line-format nil)
                            (setq-local tab-line-format nil)
                            (erase-buffer)
                            (insert "w2-sibling\nline-2\n")
                            (goto-char (point-min))
                            (setq-local header-line-format
                                        '((:eval (progn
                                                   (setq wskip-hl2 (1+ wskip-hl2))
                                                   (when wskip-fire-once
                                                     (setq wskip-fire-once nil)
                                                     (force-mode-line-update t))
                                                   " W2-HL ")))))
                          (force-mode-line-update t)
                          (redisplay t)
                          ;; Pass 1: dirty both buffers without force-mode-line-update
                          ;; so zero-chrome w1 renders FIRST while chrome-clean,
                          ;; then w2 renders SECOND and fires (force-mode-line-update t)
                          ;; once mid-pass.
                          (wskip-reset-counts)
                          (setq wskip-wh1 0)
                          (setq wskip-fire-once t)
                          (with-current-buffer b1
                            (save-excursion (goto-char (point-max)) (insert "x")))
                          (with-current-buffer b2
                            (save-excursion (goto-char (point-max)) (insert "y")))
                          (redisplay)
                          (let ((p1-wh1 wskip-wh1)
                                (p1-hl2 wskip-hl2))
                            ;; Pass 2: idle redisplay. Count evals against GNU.
                            (wskip-reset-counts)
                            (setq wskip-wh1 0)
                            (redisplay)
                            (push (list :zero-chrome-first-sibling-force-update
                                        :p1-ran (list (> p1-wh1 0) (= p1-hl2 1))
                                        :idle (list wskip-wh1 wskip-hl2))
                                  res))))
                    (setq-default mode-line-format old-ml)))))))
      (setq-default header-line-format old-hl)
      (setq-default tab-line-format old-tl)
      (setq-default truncate-lines old-tr))

    (with-temp-file out
      (insert (format "%S\nWSKIP-ORACLE-PASS\n" (nreverse res)))))
  (kill-emacs 0))

(add-hook 'emacs-startup-hook #'wskip-run)
