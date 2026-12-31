;;; split_window_fill.el --- faces up to the border of a window  -*- lexical-binding: t; coding: utf-8 -*-

;; Each F5 shows the next case.  The echo area names it.

(setq inhibit-startup-screen t
      truncate-partial-width-windows nil)

(defun split-fill-show (truncate &rest strings)
  (setq truncate-lines truncate)
  (apply #'insert strings))

(defun split-fill-margins ()
  (setq left-margin-width 3 right-margin-width 6)
  (set-window-buffer nil (current-buffer)))

(defun split-fill-margin (margin string)
  (propertize " " 'display (list (list 'margin margin) string)))

(defconst split-fill-red '(:background "red"))

(defvar split-fill-cases
  `(("short mode line"
     . ,(lambda () (setq mode-line-format "mode line") (split-fill-show t "text\n")))
    ("empty mode line"
     . ,(lambda () (setq mode-line-format "") (split-fill-show t "text\n")))
    ("mode line that comes out empty"
     . ,(lambda ()
          (setq mode-line-format '("" (:eval nil) (nil "no")))
          (split-fill-show t "text\n")))
    ("empty header line and tab line"
     . ,(lambda ()
          (setq header-line-format "" tab-line-format "")
          (split-fill-show t "text\n")))
    ("mode line of just that width"
     . ,(lambda ()
          (setq mode-line-format (make-string 39 ?m)) (split-fill-show t "text\n")))
    ("space in the mode line"
     . ,(lambda ()
          (setq mode-line-format
                (list "mode" (propertize " " 'display '(space :align-to 20)) "end"))
          (split-fill-show t "text\n")))
    ("short header line and tab line"
     . ,(lambda ()
          (setq header-line-format "header" tab-line-format "tabs")
          (split-fill-show t "text\n")))
    ("tab over the border, truncated"
     . ,(lambda ()
          (split-fill-show
           t (propertize (concat (make-string 33 ?a) "\tb") 'face split-fill-red) "\n"
           (propertize (concat (make-string 37 ?a) "\tb") 'face split-fill-red) "\n"
           (propertize (concat (make-string 38 ?a) "\tb") 'face split-fill-red) "\n")))
    ("space over the border"
     . ,(lambda ()
          (split-fill-show
           t (make-string 30 ?a)
           (propertize " " 'display '(space :width 20) 'face split-fill-red) "b\n")))
    ("face to the edge"
     . ,(lambda ()
          (split-fill-show
           t (propertize "ab\n\nabcdef\n" 'face '(:background "red" :extend t)))))
    ("empty margins"
     . ,(lambda () (split-fill-margins) (split-fill-show nil "text\n\nmore")))
    ("margin strings beside cut lines"
     . ,(lambda ()
          (split-fill-margins)
          (split-fill-show
           t (split-fill-margin 'right-margin "cut") (make-string 60 ?t) "\nx\n"
           (split-fill-margin 'right-margin "rtl") "שלום\n")))
    ("a right margin of one column"
     . ,(lambda ()
          (setq right-margin-width 1)
          (set-window-buffer nil (current-buffer))
          (split-fill-show t "a" (split-fill-margin 'right-margin "R") "b\n")))
    ("strings in the margins"
     . ,(lambda ()
          (split-fill-margins)
          (split-fill-show
           nil "text" (split-fill-margin 'left-margin "L")
           (split-fill-margin 'right-margin "R")
           "\nfull" (split-fill-margin 'right-margin "12345")
           "\nlong" (split-fill-margin 'right-margin "123456789")
           "\nface" (split-fill-margin
                      'right-margin (propertize "ab" 'face split-fill-red))
           "\nplain\n" (make-string 60 ?w)
           (split-fill-margin 'right-margin "W") "\n")))
    ("two strings in a margin"
     . ,(lambda ()
          (split-fill-margins)
          (split-fill-show
           nil (split-fill-margin 'left-margin "A") (split-fill-margin 'left-margin "B")
           (split-fill-margin 'right-margin "CD") (split-fill-margin 'right-margin "EF")
           "start\n" (split-fill-margin 'left-margin "G") "x"
           (split-fill-margin 'left-margin "H") "middle\n"
           (split-fill-margin 'left-margin "IJKL") (split-fill-margin 'left-margin "MN")
           "long\n")
          (let ((first (make-overlay 1 1)) (second (make-overlay 1 1)))
            (overlay-put first 'priority 1)
            (overlay-put first 'before-string (split-fill-margin 'right-margin "1"))
            (overlay-put second 'priority 2)
            (overlay-put second 'before-string (split-fill-margin 'right-margin "2")))))
    ("a margin face with a background"
     . ,(lambda ()
          (set-face-background 'margin "red")
          (split-fill-margins)
          (split-fill-show
           nil "text\n" (split-fill-margin 'left-margin "L")
           (split-fill-margin 'right-margin "R") "strings\n\n"
           (propertize "ab\n" 'face '(:background "blue" :extend t)) "end")))))

(defun split-fill-next ()
  (interactive)
  (let ((case (pop split-fill-cases)))
    (delete-other-windows)
    (switch-to-buffer (generate-new-buffer "fill"))
    (setq mode-line-format "%-")
    (funcall (cdr case))
    (goto-char (point-min))
    (split-window-right 40)
    (message "case: %s" (car case))))

(global-set-key [f5] #'split-fill-next)
