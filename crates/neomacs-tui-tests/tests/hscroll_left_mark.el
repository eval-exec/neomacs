;;; hscroll_left_mark.el --- windows scrolled sideways  -*- lexical-binding: t; coding: utf-8 -*-

;; Each F5 shows the next case.  The echo area names it.

(setq inhibit-startup-screen t
      auto-hscroll-mode nil
      mode-line-format "mode line%-")

(defconst hscroll-mark-lines
  "abcdefghijklmnop\nghi\n\nabcde\nabcdef\na\tb\n漢字\nab漢x\n12漢字x\nxyz longer line\n")

(defconst hscroll-mark-rtl
  "שלום עולם טוב\nשלו\n\nשלום \nשלוםעול\nשל\tום\nשלוםab\n")

(defun hscroll-mark-show (columns text)
  (setq truncate-lines t)
  (insert text)
  (set-window-hscroll nil columns))

(defvar hscroll-mark-cases
  `(("lines" . ,(lambda () (hscroll-mark-show 5 hscroll-mark-lines)))
    ("short last line" . ,(lambda () (hscroll-mark-show 5 "abcdefgh\nabc")))
    ("last line of just that width" . ,(lambda () (hscroll-mark-show 5 "abcdefgh\nabcde")))
    ("no last line" . ,(lambda () (hscroll-mark-show 5 "abc\n")))
    ("one line" . ,(lambda () (hscroll-mark-show 5 "abc")))
    ("empty buffer" . ,(lambda () (hscroll-mark-show 5 "")))
    ("right to left" . ,(lambda () (hscroll-mark-show 5 hscroll-mark-rtl)))
    ("right to left, short last line" . ,(lambda () (hscroll-mark-show 5 "שלום עולם\nשלו")))
    ("line numbers"
     . ,(lambda () (setq display-line-numbers t) (hscroll-mark-show 5 hscroll-mark-lines)))
    ("line numbers, short last line"
     . ,(lambda () (setq display-line-numbers t) (hscroll-mark-show 5 "abcdefgh\nabc")))
    ("line numbers, last line of just that width"
     . ,(lambda () (setq display-line-numbers t) (hscroll-mark-show 5 "abcdefgh\nabcde")))
    ("replaced text"
     . ,(lambda ()
          (hscroll-mark-show
           5 (concat "a" (propertize "X" 'display "s") "\n"
                     (propertize "hidden" 'invisible t) "\n"
                     "a" (propertize "X" 'display "string") "\n"
                     "a" (propertize " " 'display '(space :width 2)) "\nabcdefg\n"
                     "abcd" (propertize " " 'display '(space :width 4)) "x\n"))))
    ("overlay strings"
     . ,(lambda ()
          (hscroll-mark-show 5 "ab\n\nabcdefgh\nab\n")
          (overlay-put (make-overlay 3 3) 'after-string "s")
          (overlay-put (make-overlay 4 4) 'before-string "s")
          (overlay-put (make-overlay 14 14) 'before-string "long string")))
    ("a face to the edge"
     . ,(lambda ()
          (hscroll-mark-show
           5 (propertize "abcdefgh\nab\n\nabc\n" 'face '(:background "red" :extend t)))))
    ("a prefix"
     . ,(lambda () (setq line-prefix "> ") (hscroll-mark-show 5 "abcdefgh\nab\n\nabc")))
    ("one column" . ,(lambda () (hscroll-mark-show 1 "abc\na\n\nab")))
    ("very long lines"
     . ,(lambda ()
          (setq-local long-line-threshold 100 large-hscroll-threshold 20)
          (hscroll-mark-show
           60 (concat (make-string 200 ?a) "\n" (make-string 30 ?b) "\n\n"
                      (make-string 60 ?c) "\n" (make-string 61 ?d) "\n"
                      (make-string 40 ?e)))))
    ("very long lines with a prefix and numbers"
     . ,(lambda ()
          (setq-local long-line-threshold 100 large-hscroll-threshold 20)
          (setq line-prefix "> " display-line-numbers t)
          (hscroll-mark-show
           60 (concat (make-string 200 ?a) "\n" (make-string 30 ?b) "\n\n"
                      (make-string 40 ?c)))
          10))
    ("strings after the text"
     . ,(lambda ()
          (hscroll-mark-show 5 "abcdefgh\n")
          (overlay-put (make-overlay 10 10) 'before-string "long string")))
    ("strings of several lines"
     . ,(lambda ()
          (hscroll-mark-show 5 "abcdefgh\nab\nabcdefgh\n")
          (overlay-put (make-overlay 12 12) 'after-string "s\nlong string\nt")))
    ("point on a hidden line"
     . ,(lambda () (hscroll-mark-show 5 "abcdefgh\nab\nabcdefgh\n") 11))
    ("point on the hidden last line"
     . ,(lambda () (hscroll-mark-show 5 "abcdefgh\nab") 12))))

(defun hscroll-mark-next ()
  (interactive)
  (let ((case (pop hscroll-mark-cases))
        (inhibit-message nil))
    (delete-other-windows)
    (switch-to-buffer (generate-new-buffer "scrolled"))
    (setq mode-line-format "mode line%-")
    (set-window-hscroll nil 0)
    (let ((point (funcall (cdr case))))
      (goto-char (if (integerp point) point (point-min))))
    (set-window-start nil (point-min))
    ;; The same window again, beside another one.
    (let ((beside (split-window-right 40)))
      (set-window-hscroll beside (window-hscroll)))
    (message "case: %s" (car case))))

(global-set-key [f5] #'hscroll-mark-next)
