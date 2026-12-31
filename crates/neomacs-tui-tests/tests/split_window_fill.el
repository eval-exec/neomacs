;;; split_window_fill.el --- faces up to the border of a window  -*- lexical-binding: t; coding: utf-8 -*-

;; Each F5 shows the next case.  The echo area names it.

(setq inhibit-startup-screen t
      truncate-partial-width-windows nil)

(defun split-fill-show (truncate &rest strings)
  (setq truncate-lines truncate)
  (apply #'insert strings))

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
           t (propertize "ab\n\nabcdef\n" 'face '(:background "red" :extend t)))))))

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
