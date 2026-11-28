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

(defun ctl-posn-table (entry)
  "A display table mapping CR to ENTRY."
  (let ((table (make-display-table))) (aset table ?\r entry) table))

(defvar ctl-posn-saved-glyphless nil "The `glyphless-char-display' CR entry.")

(defun ctl-posn-hscroll (columns)
  "Truncate lines and scroll the window COLUMNS to the left, with no auto-hscroll."
  (setq truncate-lines t
        auto-hscroll-mode nil)
  (set-window-hscroll nil columns))

(defconst ctl-posn-shapes
  `((one-cr "{\r" 1) (abc-cr "abc\r" 3) (bol-cr "\r" 0) (mid-cr "ab\rcd" 2)
    (two-cr "a\r\r" 2) (tab-cr "\t\r" 1) (ctl-a "x\1y" 1) (cr-after-wide "中\r" 1)
    ;; Which display table decides: GNU `window_display_table' falls back
    ;; from the buffer's table (its default included) to the standard one.
    (std-table "{\r" 1 ,(lambda () (setq standard-display-table (ctl-posn-table [?< ?>])))
               ,(lambda () (setq standard-display-table nil)))
    (std-table-empty "{\r" 1 ,(lambda () (setq standard-display-table (ctl-posn-table [])))
                     ,(lambda () (setq standard-display-table nil)))
    (default-table "{\r" 1 ,(lambda () (setq-default buffer-display-table (ctl-posn-table [?< ?>])))
                   ,(lambda () (setq-default buffer-display-table nil)))
    (local-table "{\r" 1 ,(lambda () (setq buffer-display-table (ctl-posn-table [?< ?>]))))
    ;; Branches that are not a display vector in GNU.
    (display-prop ,(concat "{" (propertize "\r" 'display "CR")) 1)
    (glyphless "{\r" 1
               ,(lambda ()
                  (setq ctl-posn-saved-glyphless (aref glyphless-char-display ?\r))
                  (aset glyphless-char-display ?\r 'zero-width))
               ,(lambda () (aset glyphless-char-display ?\r ctl-posn-saved-glyphless))
               ;; Point's fields only: the glyphless display of the CR itself
               ;; is a separate difference (Neomacs still draws ^M), so the
               ;; next character's x and the hit after it are not compared.
               point-only)
    ;; Horizontal scrolling: the previous char visible, first visible, hidden.
    (hscroll-mid "abcdefghij{\r" 11 ,(lambda () (ctl-posn-hscroll 3))
                 ,(lambda () (setq auto-hscroll-mode t)))
    (hscroll-first "abc{\r" 4 ,(lambda () (ctl-posn-hscroll 3))
                   ,(lambda () (setq auto-hscroll-mode t)))
    ;; Point's fields only: the next character is hidden too, and for a
    ;; hidden position other than the one queried Neomacs still answers the
    ;; row's start marker where GNU answers nil -- a separate difference.
    (hscroll-off "abcdefghij{\rxyz" 11 ,(lambda () (ctl-posn-hscroll 14))
                 ,(lambda () (setq auto-hscroll-mode t)) point-only))
  "(NAME LINE-2 POINT-OFFSET [SETUP [CLEANUP [FIELDS]]]): line 2, point's
offset in it, a function run in the case's buffer before the text is
inserted, one run after the case is recorded, and `point-only' to compare
only point's own fields.")

(defvar ctl-posn-queue nil "The (SHAPE LNUM) cases still to record.")
(defvar ctl-posn-cleanup nil "The current case's CLEANUP function.")
(defvar ctl-posn-fields nil "`point-only' when the case compares only point's fields.")
(defvar ctl-posn-deadline nil "The `float-time' after which a wait fails.")

(defun ctl-posn-record (name lnum)
  "Record the positions of case NAME with line numbers LNUM."
  (let* ((cursor-x (aref (window-cursor-info) 1))
         (visible (pos-visible-in-window-p nil nil t))
         (posn (posn-at-point))
         (point-only (eq ctl-posn-fields 'point-only))
         (next-x (if point-only
                     '-
                   (save-excursion
                     (forward-char 1)
                     (car (posn-x-y (posn-at-point)))))))
    (ctl-posn-emit
     (format "CTL-CHAR-POSN %s %d %S %S %S %S"
             name (if lnum 1 0)
             (car (posn-x-y posn))
             (car visible)
             next-x
             (if point-only
                 '-
               (posn-point (posn-at-x-y (+ cursor-x 17) (cadr visible))))))))

(defun ctl-posn-settle (name lnum)
  "Redisplay until point's geometry is available, then record and continue."
  (condition-case err
      (progn
        (set-buffer (window-buffer))
        (redisplay t)
        (cond
         ((and (window-cursor-info) (pos-visible-in-window-p nil nil t))
          (ctl-posn-record name lnum)
          (when ctl-posn-cleanup (funcall ctl-posn-cleanup))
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
                     (`(,name ,line ,offset ,setup ,cleanup ,fields) shape))
          (switch-to-buffer (get-buffer-create (format "ctl-posn-%s-%s" name lnum)))
          (delete-other-windows)
          (erase-buffer)
          (display-line-numbers-mode (if lnum 1 -1))
          (when setup (funcall setup))
          (setq ctl-posn-cleanup cleanup
                ctl-posn-fields fields)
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
