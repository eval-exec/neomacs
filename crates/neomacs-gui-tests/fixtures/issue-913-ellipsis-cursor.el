;;; -*- lexical-binding: t -*-
;;; GUI oracle probe for Issue #913: invisible-text ellipsis and hidden-point
;;; cursor placement across wrapped, split, word-wrapped, truncated, and
;;; display-string rows.

(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(set-frame-size (selected-frame) 80 24)

(defvar neo-913-records nil)

(defun neo-913-record (name setup-fn)
  (with-current-buffer (get-buffer-create (format "*913-%s*" name))
    (erase-buffer)
    (setq-local display-line-numbers nil)
    (setq-local truncate-lines nil)
    (setq-local word-wrap nil)
    (setq-local buffer-invisibility-spec '((outline . t) t))
    (switch-to-buffer (current-buffer))
    (delete-other-windows)
    (funcall setup-fn)
    (redisplay t)
    (let* ((w (selected-window))
           (ci (window-cursor-info w))
           (cw (frame-char-width))
           (lh (default-line-height))
           (x (and ci (aref ci 1)))
           (y (and ci (aref ci 2))))
      (push (format "ELLIPSIS-CURSOR %s %d %d %d %d %d"
                    name
                    (window-hscroll w)
                    cw
                    lh
                    (or x -1)
                    (or y -1))
            neo-913-records))))

(defun neo-913-run ()
  ;; 1. Issue #913 exact: wrap + ellipsis + display-line-numbers (start, mid, last, after)
  (dolist (spec '(("913-lnum-start" 73)
                  ("913-lnum-mid"   78)
                  ("913-lnum-last"  92)
                  ("913-lnum-after" 93)))
    (neo-913-record (car spec)
      (lambda ()
        (setq-local display-line-numbers t)
        (setq-local word-wrap t)
        (insert (make-string 72 ?a) (make-string 20 ?x) "TAIL\n")
        (put-text-property 73 93 'invisible 'outline)
        (goto-char (cadr spec)))))

  ;; 2. Without display-line-numbers
  (neo-913-record "913-no-lnum-mid"
    (lambda ()
      (setq-local word-wrap t)
      (insert (make-string 76 ?a) (make-string 20 ?x) "TAIL\n")
      (put-text-property 77 97 'invisible 'outline)
      (goto-char 82)))

  ;; 3. Mid-row ellipsis (start, mid, last, after)
  (dolist (spec '(("midrow-start" 11)
                  ("midrow-mid"   16)
                  ("midrow-last"  30)
                  ("midrow-after" 31)))
    (neo-913-record (car spec)
      (lambda ()
        (insert (make-string 10 ?a) (make-string 20 ?x) "TAIL\n")
        (put-text-property 11 31 'invisible 'outline)
        (goto-char (cadr spec)))))

  ;; 4. Short EOL ellipsis and ellipsis covering newline
  (neo-913-record "ellipsis-eol-short"
    (lambda ()
      (insert (make-string 10 ?a) (make-string 20 ?x) "\nnext\n")
      (put-text-property 11 31 'invisible 'outline)
      (goto-char 16)))
  (neo-913-record "ellipsis-hides-nl"
    (lambda ()
      (insert (make-string 10 ?a) "\n" (make-string 15 ?x) "\nnext\n")
      (put-text-property 11 27 'invisible 'outline)
      (goto-char 16)))

  ;; 5. Split ellipsis across wrap boundary
  (dolist (spec '(("split-start" 75)
                  ("split-mid"   80)
                  ("split-last"  94)
                  ("split-after" 95)))
    (neo-913-record (car spec)
      (lambda ()
        (setq-local display-line-numbers t)
        (insert (make-string 74 ?a) (make-string 20 ?x) "TAIL\n")
        (put-text-property 75 95 'invisible 'outline)
        (goto-char (cadr spec)))))

  ;; 6. Word-wrap break directly before ellipsis & earlier space before word+ellipsis
  (neo-913-record "ww-space-before-ellipsis"
    (lambda ()
      (setq-local display-line-numbers t)
      (setq-local word-wrap t)
      (insert (make-string 73 ?a) " " (make-string 20 ?x) "TAIL\n")
      (put-text-property 75 95 'invisible 'outline)
      (goto-char 80)))
  (neo-913-record "ww-earlier-space"
    (lambda ()
      (setq-local display-line-numbers t)
      (setq-local word-wrap t)
      (insert (make-string 65 ?a) " " (make-string 8 ?b) (make-string 20 ?x) "TAIL\n")
      (put-text-property 75 95 'invisible 'outline)
      (goto-char 80)))

  ;; 7. Full-row wrap before ellipsis and before invisible-without-ellipsis
  (neo-913-record "ellipsis-fullrow"
    (lambda ()
      (setq-local display-line-numbers t)
      (insert (make-string 76 ?a) (make-string 20 ?x) "TAIL\n")
      (put-text-property 77 97 'invisible 'outline)
      (goto-char 82)))
  (neo-913-record "invis-t-fullrow"
    (lambda ()
      (setq-local display-line-numbers t)
      (insert (make-string 76 ?a) (make-string 20 ?x) "TAIL\n")
      (put-text-property 77 97 'invisible t)
      (goto-char 82)))

  ;; 8. Invisible without ellipsis mid-row, overlay ellipsis, custom display-table ellipsis, BOL ellipsis
  (neo-913-record "invis-t-mid"
    (lambda ()
      (insert (make-string 10 ?a) (make-string 20 ?x) "TAIL\n")
      (put-text-property 11 31 'invisible t)
      (goto-char 16)))
  (neo-913-record "overlay-ellipsis"
    (lambda ()
      (setq-local display-line-numbers t)
      (setq-local word-wrap t)
      (insert (make-string 72 ?a) (make-string 20 ?x) "TAIL\n")
      (let ((ov (make-overlay 73 93)))
        (overlay-put ov 'invisible 'outline))
      (goto-char 78)))
  (neo-913-record "ellipsis-custom-dt"
    (lambda ()
      (let ((dt (make-display-table)))
        (set-display-table-slot dt 4 (vconcat " [...]"))
        (setq-local buffer-display-table dt))
      (insert (make-string 10 ?a) (make-string 20 ?x) "TAIL\n")
      (put-text-property 11 31 'invisible 'outline)
      (goto-char 16)))
  (neo-913-record "ellipsis-at-bol"
    (lambda ()
      (setq-local display-line-numbers t)
      (insert (make-string 10 ?x) "TAIL\n")
      (put-text-property 1 11 'invisible 'outline)
      (goto-char 5)))

  ;; 9. Truncated row with ellipsis (both hscrolled and short)
  (neo-913-record "trunc-ellipsis-hscroll"
    (lambda ()
      (setq-local truncate-lines t)
      (setq-local auto-hscroll-mode nil)
      (setq-local display-line-numbers t)
      (insert (make-string 72 ?a) (make-string 20 ?x) "TAIL\n")
      (put-text-property 73 93 'invisible 'outline)
      (goto-char 78)
      (set-window-hscroll (selected-window) 20)))
  (neo-913-record "trunc-ellipsis-short"
    (lambda ()
      (setq-local truncate-lines t)
      (insert (make-string 10 ?a) (make-string 20 ?x) "TAIL\n")
      (put-text-property 11 31 'invisible 'outline)
      (goto-char 16)))

  ;; 10. Display string covering point (start, interior, wrap interior, preceded by invisible t)
  (neo-913-record "dispstr-mid-start"
    (lambda ()
      (insert (make-string 10 ?a) (make-string 20 ?x) "TAIL\n")
      (put-text-property 11 31 'display "REPL")
      (goto-char 11)))
  (neo-913-record "dispstr-mid-interior"
    (lambda ()
      (insert (make-string 10 ?a) (make-string 20 ?x) "TAIL\n")
      (put-text-property 11 31 'display "REPL")
      (goto-char 16)))
  (neo-913-record "dispstr-wrap-interior"
    (lambda ()
      (setq-local display-line-numbers t)
      (setq-local word-wrap t)
      (insert (make-string 72 ?a) (make-string 20 ?x) "TAIL\n")
      (put-text-property 73 93 'display "REPL")
      (goto-char 78)))
  (neo-913-record "invis-t-before-dispstr"
    (lambda ()
      (insert (make-string 10 ?a) (make-string 5 ?y) (make-string 10 ?x) "TAIL\n")
      (put-text-property 11 16 'invisible t)
      (put-text-property 16 26 'display "REPL")
      (goto-char 13)))

  (with-temp-file (getenv "NEOMACS_913_RESULT_FILE")
    (dolist (line (nreverse neo-913-records))
      (insert line "\n"))
    (insert "ELLIPSIS-CURSOR-PASS\n"))
  (kill-emacs 0))

(run-with-idle-timer 0.2 nil #'neo-913-run)
