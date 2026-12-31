;;; wrapped_tab.el --- tabs that do not fit on a screen line  -*- lexical-binding: t; coding: utf-8 -*-

;; Each F5 shows the next case.  The echo area names it.

(setq inhibit-startup-screen t
      truncate-partial-width-windows nil
      mode-line-format "%-")

(defconst wrapped-tab-red '(:background "red"))

(defun wrapped-tab-lines (from to &optional blank)
  "Insert lines of FROM to TO letters, each with BLANK and a letter after it."
  (while (<= from to)
    (insert (make-string from ?a) (or blank (propertize "\t" 'face wrapped-tab-red))
            "b\n")
    (setq from (1+ from))))

(defvar wrapped-tab-cases
  `(("beside a window" 40 . ,(lambda () (wrapped-tab-lines 31 40)))
    ("whole width" nil . ,(lambda () (wrapped-tab-lines (- (window-width) 9) (window-width))))
    ("two tabs" 40
     . ,(lambda ()
          (wrapped-tab-lines 28 40 (propertize "\t\t" 'face wrapped-tab-red))))
    ("wide tabs" 40 . ,(lambda () (setq tab-width 30) (wrapped-tab-lines 28 40)))
    ("line numbers" 40
     . ,(lambda () (setq display-line-numbers t) (wrapped-tab-lines 26 37)))
    ("a wrap prefix" 40
     . ,(lambda () (setq wrap-prefix "> ") (wrapped-tab-lines 31 40)))
    ("word wrap" 40 . ,(lambda () (setq word-wrap t) (wrapped-tab-lines 31 40)))
    ("words before the tab" 40
     . ,(lambda ()
          (setq word-wrap t)
          (insert "aaaa bbbb cccc dddd eeee ffff gggg hhh\tb\n"
                  "aaaa bbbb cccc dddd eeee ffff ggg \t\tb\n")))
    ("point on the tab" 40
     . ,(lambda () (wrapped-tab-lines 33 33) (- (point) 3)))
    ("point on a tab that starts the next row" 40
     . ,(lambda () (wrapped-tab-lines 38 38) (- (point) 3)))
    ("point after the tab" 40
     . ,(lambda () (wrapped-tab-lines 33 33) (- (point) 2)))))

(defun wrapped-tab-next ()
  (interactive)
  (let ((case (pop wrapped-tab-cases)))
    (delete-other-windows)
    (switch-to-buffer (generate-new-buffer "tab"))
    (setq mode-line-format "%-")
    (let ((point (funcall (cddr case))))
      (goto-char (if (integerp point) point (point-min))))
    (when (cadr case) (split-window-right (cadr case)))
    (message "case: %s" (car case))))

(global-set-key [f5] #'wrapped-tab-next)
