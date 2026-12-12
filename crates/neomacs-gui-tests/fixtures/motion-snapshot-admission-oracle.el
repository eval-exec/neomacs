;;; motion-snapshot-admission-oracle.el --- GNU 31.1 GUI oracle for motion/position snapshot admission across all 6 #22138 classes -*- lexical-binding: t; -*-

;; Tests lay-out-once, move point (or flip Lisp state) with no buffer edit, then
;; query `vertical-motion`, `pos-visible-in-window-p`, `posn-at-point`,
;; `line-pixel-height`, and `window-text-pixel-size` across:
;;   1. `(when ...)` display specs (text prop, variable flip without point move,
;;      wrap-prefix, line-prefix text property, overlay after-string)
;;   2. Explicit `cursor` text properties (display string, overlay before-string,
;;      buffer text)
;;   3. Non-face overlays (`before-string`, `after-string`, `display`)
;;   4. `line-prefix` / `wrap-prefix` (static & dynamic)
;;   5. Pending fontification (`fontification-functions` with unfontified text,
;;      both after bare point move and without point move, plus already-fontified)
;;   6. Overlay arrows (`overlay-arrow-position`, static and moved marker)
;;   7. A live overlay string plist changed without a buffer or overlay edit

(defun msa-prep (name)
  (let ((buf (get-buffer-create name)))
    (switch-to-buffer buf)
    (delete-other-windows)
    (erase-buffer)
    (setq-local truncate-lines nil)
    buf))

(condition-case err
    (let ((out-file (or (getenv "NEOMACS_MOTION_SNAPSHOT_ADMISSION_RESULT")
                        (error "NEOMACS_MOTION_SNAPSHOT_ADMISSION_RESULT not set")))
          (rows nil))

      ;; 1a: text-property `(when (< (point) 20) ...)` after bare point move
      (msa-prep "*msa-1a*")
      (dotimes (_ 20) (insert "line\n"))
      (put-text-property 31 32 'display '(when (< (point) 20) . "A\nB\nC\n"))
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (let ((y1 (nth 1 (pos-visible-in-window-p 40 nil t)))
            (sz1 (window-text-pixel-size nil 1 40)))
        (goto-char 61)
        (let* ((y2 (nth 1 (pos-visible-in-window-p 40 nil t)))
               (sz2 (window-text-pixel-size nil 1 40))
               (moved (vertical-motion -10))
               (pt (point)))
          (push (format "1a-when-text-prop moved=%S pt=%S y2_lt_y1=%S sz2_lt_sz1=%S"
                        moved pt (and y1 y2 (< y2 y1)) (< (cdr sz2) (cdr sz1))) rows)))

      ;; 1b: `(when var ...)` flipped by `setq` WITHOUT point move AND WITH point move
      (defvar msa-when-flag t)
      (setq msa-when-flag t)
      (msa-prep "*msa-1b*")
      (dotimes (_ 20) (insert "line\n"))
      (put-text-property 31 32 'display '(when msa-when-flag . "A\nB\nC\n"))
      (goto-char 61) (set-window-start nil 1 t) (redisplay t)
      (let ((y0 (nth 1 (pos-visible-in-window-p 40 nil t))))
        (setq msa-when-flag nil)
        (let* ((y-nomove (nth 1 (pos-visible-in-window-p 40 nil t)))
               (moved-nomove (save-excursion (list (vertical-motion -10) (point)))))
          (goto-char 66)
          (let* ((y-move (nth 1 (pos-visible-in-window-p 40 nil t)))
                 (moved-move (list (vertical-motion -10) (point))))
            (push (format "1b-when-var nomove=%S move=%S y_nomove_lt_y0=%S y_move_lt_y0=%S"
                          moved-nomove moved-move
                          (and y0 y-nomove (< y-nomove y0))
                          (and y0 y-move (< y-move y0))) rows))))

      ;; 1c: `line-pixel-height` with `(when var ...)` flipped WITHOUT point move
      (defvar msa-lph-flag t)
      (setq msa-lph-flag t)
      (msa-prep "*msa-1c*")
      (dotimes (_ 10) (insert "line0123456789\n"))
      (put-text-property 1 5 'display
                         `(when msa-lph-flag . ,(propertize "TALL" 'face '(:height 2.5))))
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (let ((h1 (line-pixel-height)))
        (setq msa-lph-flag nil)
        (let ((h2 (line-pixel-height)))
          (push (format "1c-lph-when-var-nomove h1_gt_h2=%S" (> h1 h2)) rows)))

      ;; 1d: overlay `after-string` containing `(when (< (point) 20) ...)`
      (msa-prep "*msa-1d*")
      (dotimes (_ 20) (insert "line\n"))
      (let ((ov (make-overlay 31 31)))
        (overlay-put ov 'after-string (propertize "X" 'display '(when (< (point) 20) . "A\nB\nC\n"))))
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (let ((y1 (nth 1 (pos-visible-in-window-p 40 nil t))))
        (goto-char 61)
        (let* ((y2 (nth 1 (pos-visible-in-window-p 40 nil t)))
               (moved (vertical-motion -10))
               (pt (point)))
          (push (format "1d-after-string-when moved=%S pt=%S y2_lt_y1=%S"
                        moved pt (and y1 y2 (< y2 y1))) rows)))

      ;; 1e: `window-text-pixel-size` backward offset with `(when (< (point) 20) ...)`
      (msa-prep "*msa-1e*")
      (dotimes (_ 20) (insert "line\n"))
      (put-text-property 31 32 'display '(when (< (point) 20) . "A\nB\nC\n"))
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (let ((b1 (window-text-pixel-size nil (cons 41 -60) 41 nil nil nil t)))
        (goto-char 61)
        (let ((b2 (window-text-pixel-size nil (cons 41 -60) 41 nil nil nil t)))
          (push (format "1e-wtps-back-when start2_lt_start1=%S" (< (nth 2 b2) (nth 2 b1))) rows)))

      ;; 2a: explicit `cursor` text property on display string
      (msa-prep "*msa-2a*")
      (insert "abcde\n0123456789\nklmno\n")
      (put-text-property 7 12 'display (propertize "ABCDEFGH" 'cursor 4))
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (let ((p1-before (pos-visible-in-window-p 7 nil t))
            (col1-before (car (posn-col-row (posn-at-point 7)))))
        (goto-char 7)
        (let* ((p1-after (pos-visible-in-window-p 7 nil t))
               (col1-after (car (posn-col-row (posn-at-point 7))))
               (vm-fwd (save-excursion (list (vertical-motion '(4 . 1)) (point))))
               (vm-zero (save-excursion (list (vertical-motion 0) (point)))))
          (push (format "2a-cursor-display x_eq=%S col=%S->%S vm_fwd=%S vm_zero=%S"
                        (equal (car p1-before) (car p1-after))
                        col1-before col1-after vm-fwd vm-zero) rows)))

      ;; 2b: overlay `before-string` with `cursor` property
      (msa-prep "*msa-2b*")
      (insert "line0\nline1\nline2\nline3\n")
      (let ((ov (make-overlay 7 7)))
        (overlay-put ov 'before-string (propertize "PRE1\nPRE2:" 'cursor 6)))
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (let ((p-before (pos-visible-in-window-p 7 nil t))
            (cr-before (posn-col-row (posn-at-point 7))))
        (goto-char 7)
        (let* ((p-after (pos-visible-in-window-p 7 nil t))
               (cr-after (posn-col-row (posn-at-point 7)))
               (vm-down (save-excursion (list (vertical-motion 1) (point))))
               (vm-up (save-excursion (list (vertical-motion -1) (point)))))
          (push (format "2b-cursor-before-str xy_eq=%S cr=%S->%S vm_down=%S vm_up=%S"
                        (equal (list (nth 0 p-before) (nth 1 p-before))
                               (list (nth 0 p-after) (nth 1 p-after)))
                        cr-before cr-after vm-down vm-up) rows)))

      ;; 2c: explicit `cursor` property on buffer text
      (msa-prep "*msa-2c*")
      (insert "line0\n0123456789\nline2\n")
      (put-text-property 7 10 'cursor 2)
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (goto-char 7)
      (let* ((p-after (pos-visible-in-window-p 7 nil t))
             (cr-after (posn-col-row (posn-at-point 7)))
             (vm-down (save-excursion (list (vertical-motion 1) (point)))))
        (push (format "2c-cursor-text x_gt_0=%S cr=%S vm_down=%S"
                      (and (car p-after) (> (car p-after) 0)) cr-after vm-down) rows))

      ;; 3: non-face overlays (`before-string`, `after-string`, `display`)
      (msa-prep "*msa-3*")
      (insert "aaaa\nbbbb\ncccc\ndddd\neeee\n")
      (let ((ov1 (make-overlay 6 6))
            (ov2 (make-overlay 10 10))
            (ov3 (make-overlay 11 15)))
        (overlay-put ov1 'before-string "BB\n")
        (overlay-put ov2 'after-string "\nAA")
        (overlay-put ov3 'display "X\nY\nZ"))
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (goto-char 21)
      (let* ((vm-up1 (save-excursion (list (vertical-motion -1) (point))))
             (vm-up3 (save-excursion (list (vertical-motion -3) (point))))
             (vm-up5 (save-excursion (list (vertical-motion -5) (point))))
             (cr-21 (posn-col-row (posn-at-point 21)))
             (cr-6 (posn-col-row (posn-at-point 6))))
        (push (format "3-nonface-ov up1=%S up3=%S up5=%S cr21=%S cr6=%S"
                      vm-up1 vm-up3 vm-up5 cr-21 cr-6) rows))

      ;; 4a: static `line-prefix` / `wrap-prefix` text properties
      (msa-prep "*msa-4a*")
      (dotimes (i 6) (insert (format "%02d-%s\n" i (make-string 100 ?x))))
      (put-text-property 1 (point-max) 'line-prefix "LP:")
      (put-text-property 1 (point-max) 'wrap-prefix "WP:  ")
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (goto-char 5)
      (let* ((vm-g1 (save-excursion (list (vertical-motion '(10 . 1)) (point))))
             (vm-g2 (save-excursion (list (vertical-motion '(10 . 2)) (point))))
             (cr-5 (posn-col-row (posn-at-point 5))))
        (goto-char 110)
        (let* ((vm-back (save-excursion (list (vertical-motion '(10 . -1)) (point))))
               (cr-110 (posn-col-row (posn-at-point 110))))
          (push (format "4a-prefix-static g1=%S g2=%S back=%S cr5=%S cr110=%S"
                        vm-g1 vm-g2 vm-back cr-5 cr-110) rows)))

      ;; 4b: dynamic `(when ...)` in `line-prefix` & `wrap-prefix` text properties
      (msa-prep "*msa-4b*")
      (dotimes (_ 4) (insert (make-string 120 ?a) "\n"))
      (put-text-property 1 (point-max) 'line-prefix
                         (propertize "P" 'display '(when (< (point) 20) . "PPPPPPPPPP")))
      (put-text-property 1 (point-max) 'wrap-prefix
                         (propertize "W" 'display '(when (< (point) 20) . "WWWWWWWWWW")))
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (let ((lx1 (car (pos-visible-in-window-p 1 nil t)))
            (wx1 (car (pos-visible-in-window-p 90 nil t))))
        (goto-char 200)
        (let ((lx2 (car (pos-visible-in-window-p 1 nil t)))
              (wx2 (car (pos-visible-in-window-p 90 nil t))))
          (push (format "4b-prefix-when lx2_lt_lx1=%S wx2_lt_wx1=%S"
                        (and lx1 lx2 (< lx2 lx1))
                        (and wx1 wx2 (< wx2 wx1))) rows)))

      ;; 5a: pending `fontification-functions` after bare point move
      (let ((calls 0))
        (msa-prep "*msa-5a*")
        (dotimes (_ 20) (insert "line\n"))
        (setq-local fontification-functions
                    (list (lambda (pos)
                            (setq calls (1+ calls))
                            (when (and (>= (point) 50) (<= pos 35))
                              (with-silent-modifications
                                (put-text-property 31 32 'display "F1\nF2\nF3\n")
                                (put-text-property 1 (point-max) 'fontified t))))))
        (goto-char 1) (set-window-start nil 1 t) (redisplay t)
        (let ((c0 calls))
          (goto-char 61)
          (let* ((moved (vertical-motion -10))
                 (pt (point))
                 (c1 calls)
                 (r40 (cdr (posn-col-row (posn-at-point 40)))))
            (push (format "5a-pending-fontify-move calls_inc=%S moved=%S pt=%S r40=%S"
                          (> c1 c0) moved pt r40) rows))))

      ;; 5b: pending `fontification-functions` WITHOUT point move
      (let ((calls 0)
            (armed nil))
        (msa-prep "*msa-5b*")
        (dotimes (_ 20) (insert "line\n"))
        (setq-local fontification-functions
                    (list (lambda (pos)
                            (setq calls (1+ calls))
                            (when (and armed (<= pos 35))
                              (with-silent-modifications
                                (put-text-property 31 32 'display "F1\nF2\nF3\n")
                                (put-text-property 1 (point-max) 'fontified t))))))
        (goto-char 61) (set-window-start nil 1 t) (redisplay t)
        (setq armed t)
        (let* ((c0 calls)
               (moved (save-excursion (list (vertical-motion -10) (point))))
               (c1 calls)
               (r40 (cdr (posn-col-row (posn-at-point 40)))))
          (push (format "5b-pending-fontify-nomove calls_inc=%S moved=%S r40=%S"
                        (> c1 c0) moved r40) rows)))

      ;; 5c: already-fontified positive case (steady-state jit-lock must not refire)
      (let ((calls 0))
        (msa-prep "*msa-5c*")
        (dotimes (_ 20) (insert "line\n"))
        (put-text-property 1 (point-max) 'fontified t)
        (put-text-property 1 15 'face 'bold)
        (put-text-property 15 35 'face 'italic)
        (setq-local fontification-functions
                    (list (lambda (_pos) (setq calls (1+ calls)))))
        (goto-char 1) (set-window-start nil 1 t) (redisplay t)
        (goto-char 46)
        (let* ((moved (save-excursion (list (vertical-motion -3) (point))))
               (cr (posn-col-row (posn-at-point 46))))
          (push (format "5c-already-fontified calls=%S moved=%S cr=%S"
                        calls moved cr) rows)))

      ;; 5d: scroll-carried snapshot with `(when var ...)` flipped WITHOUT redisplay
      (defvar msa-scroll-flag t)
      (setq msa-scroll-flag t)
      (msa-prep "*msa-5d*")
      (dotimes (i 60) (insert (format "L%02d\n" i)))
      (put-text-property 25 26 'display
                         `(when msa-scroll-flag . ,(propertize "S1\nS2\nS3\n" 'face '(:height 2.0))))
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (scroll-up 3)
      (let ((y0 (nth 1 (pos-visible-in-window-p 37 nil t)))
            (h0 (save-excursion (goto-char 25) (line-pixel-height))))
        (setq msa-scroll-flag nil)
        (let* ((y1 (nth 1 (pos-visible-in-window-p 37 nil t)))
               (h1 (save-excursion (goto-char 25) (line-pixel-height)))
               (moved (save-excursion (goto-char 41) (list (vertical-motion -6) (point))))
               (r37 (cdr (posn-col-row (posn-at-point 37)))))
          (push (format "5d-scroll-carried-when y1_lt_y0=%S h0_gt_h1=%S moved=%S r37=%S"
                        (and y0 y1 (< y1 y0)) (> h0 h1) moved r37) rows)))

      ;; 5e: scroll-carried snapshot with pending `fontification-functions` armed WITHOUT redisplay
      (let ((calls 0)
            (armed nil))
        (msa-prep "*msa-5e*")
        (dotimes (i 60) (insert (format "L%02d\n" i)))
        (setq-local fontification-functions
                    (list (lambda (pos)
                            (setq calls (1+ calls))
                            (when (and armed (<= pos 30))
                              (with-silent-modifications
                                (put-text-property 25 26 'display "F1\nF2\nF3\n")
                                (put-text-property 1 (point-max) 'fontified t))))))
        (goto-char 1) (set-window-start nil 1 t) (redisplay t)
        (scroll-up 3)
        (setq armed t)
        (let* ((c0 calls)
               (moved (save-excursion (goto-char 41) (list (vertical-motion -6) (point))))
               (c1 calls)
               (r37 (cdr (posn-col-row (posn-at-point 37)))))
          (push (format "5e-scroll-carried-fontify calls_inc=%S moved=%S r37=%S"
                        (> c1 c0) moved r37) rows)))

      ;; 5f: continued line at `window-start` with unfontified prefix before `window-start`
      (let ((calls 0)
            (armed nil))
        (msa-prep "*msa-5f*")
        (insert (make-string 260 ?a) "\nline2\n")
        (setq-local fontification-functions
                    (list (lambda (pos)
                            (setq calls (1+ calls))
                            (when (and armed (< pos 90))
                              (with-silent-modifications
                                (put-text-property 10 11 'display "C1\nC2\nC3\n")
                                (put-text-property 1 (point-max) 'fontified t))))))
        ;; Fontify from mid-line onward, leaving prefix 1..90 unfontified.
        (put-text-property 90 (point-max) 'fontified t)
        (goto-char 95) (set-window-start nil 90 t) (redisplay t)
        (setq armed t)
        (let* ((c0 calls)
               (moved (save-excursion (list (vertical-motion 0) (point))))
               (c1 calls))
          (push (format "5f-continued-prefix-fontify calls_inc=%S moved=%S"
                        (> c1 c0) moved) rows)))

      ;; 6: overlay arrows (static and moved marker without buffer edit)
      (msa-prep "*msa-6*")
      (dotimes (_ 10) (insert "line012345\n"))
      (setq-local overlay-arrow-position (copy-marker 12))
      (goto-char 1) (set-window-start nil 1 t) (redisplay t)
      (goto-char 25)
      (let* ((vm-up1 (save-excursion (list (vertical-motion -1) (point))))
             (cr-12 (posn-col-row (posn-at-point 12))))
        (set-marker overlay-arrow-position 23)
        (goto-char 35)
        (let* ((vm-up2 (save-excursion (list (vertical-motion -1) (point))))
               (cr-23 (posn-col-row (posn-at-point 23))))
          (push (format "6-overlay-arrow up1=%S cr12=%S up2=%S cr23=%S"
                        vm-up1 cr-12 vm-up2 cr-23) rows)))

      ;; 7: a replacement added to an overlay string's live plist.
      (msa-prep "*msa-7*")
      (insert "aa\nbb\ncc\ndd\nee\n")
      (let* ((replacement "first\nsecond\nthird")
             (before (propertize "x" 'probe replacement))
             (overlay (make-overlay 5 6)))
        (overlay-put overlay 'before-string before)
        (goto-char (point-min))
        (redisplay t)
        (let ((warm (list (vertical-motion 2) (point))))
          (goto-char (point-min))
          (redisplay t)
          (setcar (text-properties-at 0 before) 'display)
          (let ((raw (list (vertical-motion 2) (point))))
            (goto-char (point-min))
            (force-window-update (selected-window))
            (redisplay t)
            (let ((forced (list (vertical-motion 2) (point))))
              (push (format "7-overlay-live-plist warm=%S raw=%S forced=%S display=%S"
                            warm raw forced
                            (eq (get-text-property 0 'display before) replacement))
                    rows)))))

      ;; A terminal child newline pops the replacement before motion lands.
      ;; The trailing plain before-string text still resumes at the anchor.
      (msa-prep "*msa-7-exhausted*")
      (insert "aa\nbb\ncc\ndd\nee\n")
      (let ((overlay (make-overlay 5 6)))
        (overlay-put overlay 'before-string
                     (concat (propertize "x" 'display "first\n") "tail")))
      (goto-char (point-min))
      (redisplay t)
      (push (format "7-overlay-exhausted motion=%S" (list (vertical-motion 2) (point))) rows)

      ;; Buffer text can change a live display query without changing a tick.
      (msa-prep "*msa-8-buffer*")
      (insert "aa\nbb\ncc\n")
      (setq-local buffer-invisibility-spec t)
      (put-text-property 4 7 'probe t)
      (goto-char 1)
      (redisplay t)
      (let ((warm (save-excursion (list (vertical-motion 2) (point))))
            (visible (pos-visible-in-window-p 7 nil t))
            (position (posn-col-row (posn-at-point 7))))
        (setcar (text-properties-at 4) 'invisible)
        (push (format "8-buffer-live-plist warm=%S raw=%S visible_changed=%S posn_changed=%S invisible=%S"
                      warm (save-excursion (list (vertical-motion 2) (point)))
                      (not (equal visible (pos-visible-in-window-p 7 nil t)))
                      (not (equal position (posn-col-row (posn-at-point 7))))
                      (invisible-p 4))
              rows))

      ;; These strings are separate live objects from the buffer intervals.
      (dolist (placement '(display overlay-display line-prefix wrap-prefix))
        (msa-prep (format "*msa-8-%s*" placement))
        (insert (make-string (+ (window-body-width) 25) ?a) "\nbb\ncc\n")
        (setq-local buffer-invisibility-spec t)
        (let* ((string (propertize "PREFIX" 'probe t))
               (position (if (eq placement 'wrap-prefix)
                             (+ (window-body-width) 4)
                           5)))
          (pcase placement
            ('display (put-text-property 1 2 'display string))
            ('overlay-display (overlay-put (make-overlay 1 2) 'display string))
            (_ (set (make-local-variable placement) string)))
          (goto-char 1)
          (redisplay t)
          (let ((warm (posn-col-row (posn-at-point position))))
            (setcar (text-properties-at 0 string) 'invisible)
            (let ((raw (posn-col-row (posn-at-point position))))
              (push (format "8-string-live-plist %S changed=%S" placement
                            (not (equal warm raw)))
                    rows)))))

      ;; The inner replacement still controls the landing when the outer
      ;; overlay source is an after-string or the target crosses several rows.
      (dolist (property '(before-string after-string))
        (msa-prep (format "*msa-9-%s*" property))
        (insert "aa\nbb\ncc\ndd\nee\n")
        (let ((overlay (if (eq property 'before-string)
                           (make-overlay 5 6)
                         (make-overlay 4 5))))
          (overlay-put overlay property (propertize "x" 'display "first\nsecond\nthird")))
        (goto-char 1)
        (redisplay t)
        (let ((results
               (mapcar (lambda (lines)
                         (save-excursion (list (vertical-motion lines) (point))))
                       '(2 3 4))))
          (push (format "9-overlay-targets %S motion=%S" property results) rows)))

      ;; Fill the remainder of the physical row with the replacement. Its
      ;; ordinary overlay tail starts on the next row at the source anchor.
      (msa-prep "*msa-9-exhausted-wrap*")
      (insert "aa\nbb\ncc\ndd\nee\n")
      (let ((overlay (make-overlay 5 6)))
        (overlay-put overlay 'before-string
                     (concat (propertize "x" 'display
                                         (make-string (1- (window-body-width)) ?x))
                             "tail")))
      (goto-char 1)
      (redisplay t)
      (push (format "9-overlay-exhausted-wrap motion=%S" (list (vertical-motion 2) (point))) rows)

      (with-temp-file out-file
        (dolist (row (nreverse rows))
          (insert row "\n")))
      (kill-emacs 0))
  (error
   (princ (format "ORACLE ERROR: %S\n" err) #'external-debugging-output)
   (kill-emacs 1)))
