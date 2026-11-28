;;; ctl-char-posn.el --- Positions around a control character -*- lexical-binding: t; -*-

;; #855: point on a character GNU displays through a display vector (^M, ^A),
;; with display-line-numbers off and on.  For each shape, after a settled
;; redisplay, record:
;;
;;   CTL-CHAR-POSN SHAPE LNUM POSN-X PV-X NEXT-POSN-X HIT
;;
;; POSN-X is `posn-at-point's X and PV-X is `pos-visible-in-window-p's X,
;; both for point.  NEXT-POSN-X is `posn-at-point's X for the character
;; after point.  HIT is the position `posn-at-x-y' finds 17 px right of the
;; drawn cursor, on the character after the two-glyph ^X.  The same stimulus
;; runs on both editors; the harness compares the records.
;;
;; Markers go to stderr first, then to NEOMACS_COMMIT_RESULT_FILE, which is
;; the copy the harness reads.  `create-lockfiles' is nil so two concurrent
;; runs never meet a lock.
(setq inhibit-startup-screen t
      create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)

(defun ctl-posn-emit (line)
  "Write LINE to stderr, then append it to NEOMACS_COMMIT_RESULT_FILE."
  (princ (concat line "\n") 'external-debugging-output)
  (let ((result-file (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (unless result-file (error "NEOMACS_COMMIT_RESULT_FILE is unset"))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat line "\n") nil result-file 'append 'silent))))

(defun ctl-posn-fail (err)
  "Report ERR and terminate; a failing report still reaches `kill-emacs'."
  (ignore-errors (ctl-posn-emit (format "COMMIT-EDITING-FAIL %S" err)))
  (kill-emacs 1))

(defconst ctl-posn-shapes
  '((one-cr "{\r" 1) (abc-cr "abc\r" 3) (bol-cr "\r" 0) (mid-cr "ab\rcd" 2)
    (two-cr "a\r\r" 2) (tab-cr "\t\r" 1) (ctl-a "x\1y" 1) (cr-after-wide "中\r" 1))
  "(NAME LINE-2 POINT-OFFSET): line 2's text and point's offset in it.")

(defvar ctl-posn-queue nil "The (SHAPE LNUM) cases still to record.")
(defvar ctl-posn-deadline nil "The `float-time' after which a wait fails.")

(defun ctl-posn-record (name lnum)
  "Record the positions of case NAME with line numbers LNUM."
  (let* ((cursor-x (aref (window-cursor-info) 1))
         (y (cdr (posn-x-y (posn-at-point))))
         (next-x (save-excursion
                   (forward-char 1)
                   (car (posn-x-y (posn-at-point))))))
    (ctl-posn-emit
     (format "CTL-CHAR-POSN %s %d %d %d %d %d"
             name (if lnum 1 0)
             (car (posn-x-y (posn-at-point)))
             (car (pos-visible-in-window-p nil nil t))
             next-x
             (posn-point (posn-at-x-y (+ cursor-x 17) y))))))

(defun ctl-posn-settle (name lnum)
  "Redisplay until point's geometry is available, then record and continue."
  (condition-case err
      (progn
        (set-buffer (window-buffer))
        (redisplay t)
        (cond
         ((and (window-cursor-info) (posn-at-point))
          (ctl-posn-record name lnum)
          (run-at-time 0.05 nil #'ctl-posn-next))
         ((> (float-time) ctl-posn-deadline)
          (error "Readiness expired: no cursor geometry for %s %s" name lnum))
         (t (run-at-time 0.05 nil #'ctl-posn-settle name lnum))))
    (error (ctl-posn-fail err))))

(defun ctl-posn-next ()
  "Set up the next queued case, or report success."
  (condition-case err
      (if (null ctl-posn-queue)
          (progn (ctl-posn-emit "COMMIT-EDITING-PASS") (kill-emacs 0))
        (pcase-let* ((`(,shape ,lnum) (pop ctl-posn-queue))
                     (`(,name ,line ,offset) shape))
          (switch-to-buffer (get-buffer-create (format "ctl-posn-%s-%s" name lnum)))
          (delete-other-windows)
          (erase-buffer)
          (display-line-numbers-mode (if lnum 1 -1))
          (insert "first line\n" line "\nlast line\n")
          (goto-char (point-min))
          (forward-line 1)
          (forward-char offset)
          (setq ctl-posn-deadline (+ (float-time) 30))
          (run-at-time 0.05 nil #'ctl-posn-settle name lnum)))
    (error (ctl-posn-fail err))))

(run-at-time
 0.5 nil
 (lambda ()
   (condition-case err
       (progn
         (dolist (shape ctl-posn-shapes)
           (push (list shape nil) ctl-posn-queue)
           (push (list shape t) ctl-posn-queue))
         (setq ctl-posn-queue (nreverse ctl-posn-queue))
         (ctl-posn-next))
     (error (ctl-posn-fail err)))))
