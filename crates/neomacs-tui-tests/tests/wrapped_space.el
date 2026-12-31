;;; wrapped_space.el --- display spaces that do not fit on a screen line  -*- lexical-binding: t; coding: utf-8 -*-

;; Each F5 shows the next case.  The echo area names it.

(load (expand-file-name "wrapped_tab.el" (file-name-directory load-file-name)) nil t)

(defun wrapped-space (&rest spec)
  "A character shown as the space that SPEC describes, on red."
  (propertize "x" 'display (cons 'space spec) 'face wrapped-tab-red))

(setq wrapped-tab-cases
      `(("a width" 40 . ,(lambda () (wrapped-tab-lines 31 40 (wrapped-space :width 5))))
        ("whole width" nil
         . ,(lambda ()
              (wrapped-tab-lines (- (window-width) 6) (window-width)
                                 (wrapped-space :width 5))))
        ("a relative width" 40
         . ,(lambda () (wrapped-tab-lines 31 40 (wrapped-space :relative-width 5))))
        ("a column" 40
         . ,(lambda () (wrapped-tab-lines 31 40 (wrapped-space :align-to 45))))
        ("a column from the second row" 40
         . ,(lambda () (wrapped-tab-lines 41 50 (wrapped-space :align-to 60))))
        ("wider than a row" 40
         . ,(lambda () (wrapped-tab-lines 0 8 (wrapped-space :width 100))))
        ("two spaces" 40
         . ,(lambda ()
              (wrapped-tab-lines 31 40 (concat (wrapped-space :width 5)
                                               (wrapped-space :width 3)))))
        ("no text after it" 40
         . ,(lambda ()
              (dotimes (i 10)
                (insert (make-string (+ i 31) ?a) (wrapped-space :width 5) "\n"))))
        ("line numbers" 40
         . ,(lambda ()
              (setq display-line-numbers t)
              (wrapped-tab-lines 26 37 (wrapped-space :width 5))))
        ("a wrap prefix" 40
         . ,(lambda ()
              (setq wrap-prefix "> ")
              (wrapped-tab-lines 31 40 (wrapped-space :width 5))))
        ("word wrap" 40
         . ,(lambda ()
              (setq word-wrap t)
              (insert "aaaa bbbb cccc dddd eeee ffff gggg hhh"
                      (wrapped-space :width 5) "b\n"
                      "aaaa bbbb cccc dddd eeee ffff gggg "
                      (wrapped-space :width 9) "b\n")))
        ("in an overlay string" 40
         . ,(lambda ()
              (wrapped-tab-lines 31 40 "")
              (goto-char (point-min))
              (while (search-forward "b" nil t)
                (overlay-put (make-overlay (1- (point)) (point)) 'before-string
                             (wrapped-space :width 5)))))
        ("in a display string" 40
         . ,(lambda ()
              (wrapped-tab-lines
               31 40
               (propertize "x" 'display (concat "<" (wrapped-space :width 5) ">")))))
        ("point on the space" 40
         . ,(lambda ()
              (wrapped-tab-lines 36 36 (wrapped-space :width 5)) (- (point) 3)))
        ("point on a space without room" 40
         . ,(lambda ()
              (wrapped-tab-lines 39 39 (wrapped-space :width 5)) (- (point) 3)))
        ("point after the space" 40
         . ,(lambda ()
              (wrapped-tab-lines 36 36 (wrapped-space :width 5)) (- (point) 2)))))
