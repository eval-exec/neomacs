;;; position-query-fontification-extent.el --- GNU oracle for GH #840 Wave 3 (W3-6b) -*- lexical-binding: t; -*-

;; Verifies GNU Emacs 31.1 `pos-visible-in-window-p` / `posn-at-point`
;; (`src/keyboard.c:13059-13102`, `src/window.c:1977-2046`,
;; `src/xdisp.c:1693-1850`) fontification extent semantics:
;;   S1. In a folded buffer with `fontification-functions`, querying a target on
;;       row 1 fontifies row 1 (`calls=(1)`) and stops after row 1 without
;;       fontifying text past the fold (`ftail=nil`).
;;   S2. When `display (when ...)` installs `fontification-functions` during a
;;       position query on row 1, the hook runs for the target (`f3=t`) and
;;       stops after row 1 (`f50=nil`).
;;   S3. Enabling `fontification-functions` after a callback-free position query
;;       invokes the hook on row 1 (`f1=t`, `calls=(1)`) while still stopping
;;       before the post-fold tail (`ftail=nil`).
;;   S4. Querying a target inside an invisible run skips fontifying positions
;;       inside the invisible span and fontifies the visible row-1 tail
;;       (`c1=(14007 1)`, `ft1=t`, `p1_list=t`, `p2_pos=14007`).
;;   S5. Querying a target on a row that continues across an invisible fold
;;       fontifies the visible tail on that same row (`c1=(14006 1)`, `ft1=t`).

(let ((out-file (or (getenv "NEOMACS_POSITION_FONTIFY_ORACLE_RESULT")
                    (error "NEOMACS_POSITION_FONTIFY_ORACLE_RESULT not set")))
      (rows nil))
  ;; S1: folded buffer with fontification-functions set before query.
  (let ((buf (get-buffer-create "*pos-fontify-s1*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (insert "first\n")
    (dotimes (_ 2000) (insert "hidden\n"))
    (let ((tail (point)))
      (insert "TAIL\n")
      (setq buffer-invisibility-spec t)
      (put-text-property 7 tail 'invisible t)
      (goto-char 1)
      (set-window-start nil 1 t)
      (setq fontification-functions nil)
      (redisplay t)
      (let ((calls nil))
        (setq fontification-functions
              (list (lambda (start)
                      (setq calls (cons start calls))
                      (put-text-property start (min (point-max) (+ start 80)) 'fontified t))))
        (let* ((p1 (pos-visible-in-window-p 2 nil t))
               (c1 (copy-sequence calls))
               (f1-1 (get-text-property 1 'fontified))
               (ft1 (get-text-property tail 'fontified))
               (p2 (posn-at-point 2))
               (c2 (copy-sequence calls))
               (ft2 (get-text-property tail 'fontified)))
          (push (format "S1 p1_list=%S c1=%S f1=%S ft1=%S p2_pos=%S c2=%S ft2=%S"
                        (consp p1) c1 f1-1 ft1 (and (consp p2) (posn-point p2)) c2 ft2)
                rows)))))

  ;; S2: display (when ...) installs fontification-functions at char 1.
  (let ((buf (get-buffer-create "*pos-fontify-s2*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (dotimes (_ 100) (insert "ordinary row\n"))
    (goto-char 1)
    (set-window-start nil 1 t)
    (setq fontification-functions nil)
    (let ((calls nil))
      (put-text-property
       1 2 'display
       `(when (progn
                (unless fontification-functions
                  (setq fontification-functions
                        (list (lambda (start)
                                (setq calls (cons start calls))
                                (put-text-property start (min (point-max) (+ start 20))
                                                   'fontified t)))))
                nil)
          . "unused"))
      (let* ((p (pos-visible-in-window-p 3 nil t))
             (ran (consp calls))
             (f3 (get-text-property 3 'fontified))
             (f50 (get-text-property 50 'fontified)))
        (push (format "S2 p_list=%S ran=%S f3=%S f50=%S"
                      (consp p) ran f3 f50)
              rows))))

  ;; S3: callback-free query followed by enabling fontification-functions.
  (let ((buf (get-buffer-create "*pos-fontify-s3*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (insert "first\n")
    (dotimes (_ 2000) (insert "hidden\n"))
    (let ((tail (point)))
      (insert "TAIL\n")
      (setq buffer-invisibility-spec t)
      (put-text-property 7 tail 'invisible t)
      (goto-char 1)
      (set-window-start nil 1 t)
      (setq fontification-functions nil)
      (let ((calls nil))
        (let ((p1 (pos-visible-in-window-p 2 nil t)))
          (setq fontification-functions
                (list (lambda (start)
                        (setq calls (cons start calls))
                        (put-text-property start (min (point-max) (+ start 80)) 'fontified t))))
          (let* ((p2 (pos-visible-in-window-p 2 nil t))
                 (f1 (get-text-property 1 'fontified))
                 (ftail (get-text-property tail 'fontified)))
            (push (format "S3 p1_list=%S p2_list=%S calls=%S f1=%S ftail=%S"
                          (consp p1) (consp p2) calls f1 ftail)
                  rows))))))

  ;; S4: target inside an invisible run (GNU handle_stop -> handle_fontified_prop).
  (let ((buf (get-buffer-create "*pos-fontify-s4*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (insert "first\n")
    (dotimes (_ 2000) (insert "hidden\n"))
    (let ((tail (point)))
      (insert "TAIL\n")
      (setq buffer-invisibility-spec t)
      (put-text-property 7 tail 'invisible t)
      (goto-char 1)
      (set-window-start nil 1 t)
      (setq fontification-functions nil)
      (redisplay t)
      (let ((calls nil))
        (setq fontification-functions
              (list (lambda (start)
                      (setq calls (cons start calls))
                      (put-text-property start (min (point-max) (+ start 80)) 'fontified t))))
        (let* ((p1 (pos-visible-in-window-p 100 nil t))
               (c1 (copy-sequence calls))
               (f1 (get-text-property 1 'fontified))
               (ft1 (get-text-property tail 'fontified))
               (p2 (posn-at-point 100))
               (c2 (copy-sequence calls))
               (ft2 (get-text-property tail 'fontified)))
          (push (format "S4 p1_list=%S c1=%S f1=%S ft1=%S p2_pos=%S c2=%S ft2=%S"
                        (consp p1) c1 f1 ft1 (and (consp p2) (posn-point p2)) c2 ft2)
                rows)))))

  ;; S5: target row continues across an invisible fold (no newline before fold).
  (let ((buf (get-buffer-create "*pos-fontify-s5*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (insert "first")
    (dotimes (_ 2000) (insert "hidden\n"))
    (let ((tail (point)))
      (insert "TAIL\n")
      (setq buffer-invisibility-spec t)
      (put-text-property 6 tail 'invisible t)
      (goto-char 1)
      (set-window-start nil 1 t)
      (setq fontification-functions nil)
      (redisplay t)
      (let ((calls nil))
        (setq fontification-functions
              (list (lambda (start)
                      (setq calls (cons start calls))
                      (put-text-property start (min (point-max) (+ start 80)) 'fontified t))))
        (let* ((p1 (pos-visible-in-window-p 1 nil t))
               (c1 (copy-sequence calls))
               (f1 (get-text-property 1 'fontified))
               (ft1 (get-text-property tail 'fontified))
               (p2 (posn-at-point 1))
               (c2 (copy-sequence calls))
               (ft2 (get-text-property tail 'fontified)))
          (push (format "S5 p1_list=%S c1=%S f1=%S ft1=%S p2_pos=%S c2=%S ft2=%S"
                        (consp p1) c1 f1 ft1 (and (consp p2) (posn-point p2)) c2 ft2)
                rows)))))

  ;; S6: 1-char-marking hook with leading invisible run 7..tail, target inside run.
  ;; GNU `it_props` (`src/xdisp.c:1012-1022`) runs `handle_fontified_prop` BEFORE
  ;; `handle_invisible_prop`, so the hook runs at char 7 before skipping 7..tail.
  (let ((buf (get-buffer-create "*pos-fontify-s6*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (insert "first\n")
    (dotimes (_ 2000) (insert "hidden\n"))
    (let ((tail (point)))
      (insert "TAIL\n")
      (setq buffer-invisibility-spec t)
      (put-text-property 7 tail 'invisible t)
      (goto-char 1)
      (set-window-start nil 1 t)
      (setq fontification-functions nil)
      (redisplay t)
      (let ((calls nil))
        (setq fontification-functions
              (list (lambda (start)
                      (setq calls (cons start calls))
                      (put-text-property start (min (point-max) (1+ start)) 'fontified t))))
        (let* ((p1 (pos-visible-in-window-p 100 nil t))
               (c1 (nreverse (copy-sequence calls)))
               (p2 (posn-at-point 100))
               (c2 (nreverse (copy-sequence calls))))
          (push (format "S6 p1_list=%S c1=%S p2_pos=%S c2=%S"
                        (consp p1) c1 (and (consp p2) (posn-point p2)) c2)
                rows)))))

  ;; S7: 1-char-marking hook with interior invisible run 6..tail on row 0.
  ;; Hook must run at char 6 (entry of the interior invisible run) before skipping.
  (let ((buf (get-buffer-create "*pos-fontify-s7*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (insert "first")
    (dotimes (_ 2000) (insert "hidden\n"))
    (let ((tail (point)))
      (insert "TAIL\n")
      (setq buffer-invisibility-spec t)
      (put-text-property 6 tail 'invisible t)
      (goto-char 1)
      (set-window-start nil 1 t)
      (setq fontification-functions nil)
      (redisplay t)
      (let ((calls nil))
        (setq fontification-functions
              (list (lambda (start)
                      (setq calls (cons start calls))
                      (put-text-property start (min (point-max) (1+ start)) 'fontified t))))
        (let* ((p1 (pos-visible-in-window-p 1 nil t))
               (c1 (nreverse (copy-sequence calls))))
          (push (format "S7 p1_list=%S c1=%S" (consp p1) c1) rows)))))

  ;; S8: two adjacent invisible runs (7..100 'a, 100..tail 'b) with 1-char hook.
  ;; GNU calls fontification-functions at 7 once (NOT at 100), then at tail.
  (let ((buf (get-buffer-create "*pos-fontify-s8*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (insert "first\n")
    (dotimes (_ 2000) (insert "hidden\n"))
    (let ((tail (point)))
      (insert "TAIL\n")
      (setq buffer-invisibility-spec t)
      (put-text-property 7 100 'invisible 'a)
      (put-text-property 100 tail 'invisible 'b)
      (goto-char 1)
      (set-window-start nil 1 t)
      (setq fontification-functions nil)
      (redisplay t)
      (let ((calls nil))
        (setq fontification-functions
              (list (lambda (start)
                      (setq calls (cons start calls))
                      (put-text-property start (min (point-max) (1+ start)) 'fontified t))))
        (let* ((p1 (pos-visible-in-window-p 50 nil t))
               (c1 (nreverse (copy-sequence calls))))
          (push (format "S8 p1_list=%S c1=%S" (consp p1) c1) rows)))))

  ;; S9: ordinary category property (no invisible on category plist) on row 1.
  (let ((buf (get-buffer-create "*pos-fontify-s9*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (dotimes (_ 40) (insert "button row\n"))
    (put 'pos-query-test-cat 'face 'bold)
    (put-text-property 1 7 'category 'pos-query-test-cat)
    (goto-char 1)
    (set-window-start nil 1 t)
    (setq fontification-functions nil)
    (redisplay t)
    (let ((calls nil))
      (setq fontification-functions
            (list (lambda (start)
                    (setq calls (cons start calls))
                    (put-text-property start (min (point-max) (+ start 20)) 'fontified t))))
      (let* ((p1 (pos-visible-in-window-p 3 nil t))
             (c1 (copy-sequence calls))
             (f1 (get-text-property 1 'fontified))
             (f200 (get-text-property 200 'fontified)))
        (push (format "S9 p1_list=%S c1=%S f1=%S f200=%S"
                      (consp p1) c1 f1 f200)
              rows))))

  (with-temp-file out-file
    (dolist (row (nreverse rows))
      (insert row "\n")))
  (kill-emacs 0))
