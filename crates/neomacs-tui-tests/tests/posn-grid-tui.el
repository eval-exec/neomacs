;;; posn-grid-tui.el --- Positions all over a terminal window  -*- lexical-binding: t; coding: utf-8 -*-

;; Ask for the position of every cell that matters in buffers of different
;; shapes, in a window as wide as the frame and in the left one of two.  Each
;; record is
;;
;;   CASE X Y POSN
;;
;; The same calls run in both editors; the test compares the records.  With
;; POSN_GRID_READY set, read mouse clicks instead and record their positions.
(setq inhibit-startup-screen t
      create-lockfiles nil)
(menu-bar-mode -1)

(defvar posn-grid-lines nil)

(defun posn-grid-plain (posn)
  "POSN without objects that print differently in every process."
  (mapcar (lambda (element)
            (cond ((windowp element) 'window)
                  ((framep element) 'frame)
                  ((stringp (car-safe element))
                   (cons (substring-no-properties (car element))
                         (cdr element)))
                  (t element)))
          posn))

(defun posn-grid-emit (&rest record)
  (push (mapconcat #'prin1-to-string record " ") posn-grid-lines))

(defun posn-grid-show (setup)
  (switch-to-buffer "posn-grid")
  (kill-all-local-variables)
  (erase-buffer)
  (remove-overlays)
  (set-window-margins nil 0 0)
  (set-window-hscroll nil 0)
  (funcall setup)
  (goto-char (point-min))
  (set-window-start nil (point-min))
  (redisplay t))

(defun posn-grid-ask-all (name setup)
  (dolist (split '(nil t))
    (delete-other-windows)
    (when split (split-window-right 40))
    (posn-grid-show setup)
    (let* ((name (if split (concat name "-split") name))
           (inside (window-inside-edges))
           (outside (window-edges))
           (left (nth 0 inside))
           (top (nth 1 inside))
           (width (- (nth 2 inside) left)))
      (dolist (y '(0 1 2 3 9))
        (dolist (x (delete-dups
                    (append (number-sequence 0 14) '(30)
                            (number-sequence (- width 14) (1- width))
                            (list (- (nth 0 outside) left) -1
                                  width (1+ width) (+ width 2) (+ width 3)
                                  (- (nth 2 outside) left 1)))))
          (posn-grid-emit name x y
                          (posn-grid-plain
                           (posn-at-x-y (+ left x) (+ top y)
                                        (selected-frame)))))))))

(defun posn-grid-truncated (hscroll &rest strings)
  (setq truncate-lines t)
  (apply #'insert strings)
  (set-window-hscroll nil hscroll))

(defconst posn-grid-cases
  `(("plain" . ,(lambda () (insert "abcdef\nghi\n\nxyz longer line here\nlast")))
    ("tab" . ,(lambda () (insert "ab\tcd\t\n\tx\ny\tq\n")))
    ("wide" . ,(lambda () (insert "a漢字b\ne\u0301x\n\C-ay\n")))
    ("invisible"
     . ,(lambda ()
          (insert "ab" (propertize "HIDDEN" 'invisible t)
                  "cdefgh\nxx" (propertize "HIDDEN" 'invisible t)
                  "\nlast\n")))
    ("display"
     . ,(lambda ()
          (insert "ab" (propertize "X" 'display "string") "cd\nq"
                  (propertize "  " 'display '(space :width 5))
                  "r\nlast\n")
          (overlay-put (make-overlay 4 4) 'before-string "BEF")))
    ("numbers"
     . ,(lambda ()
          (setq display-line-numbers t)
          (insert "abcdef\nghi\n\nxyz longer line here\nlast")))
    ("hscroll"
     . ,(lambda ()
          (posn-grid-truncated 4 "abcdefghijklmnop\nghi\n\n"
                               "xyz longer line here\nlast")))
    ("hscroll-end" . ,(lambda () (posn-grid-truncated 5 "abcdefgh\na\tb\nabc")))
    ("hscroll-empty" . ,(lambda () (posn-grid-truncated 5 "abcdefgh\n")))
    ("hscroll-wide"
     . ,(lambda ()
          (posn-grid-truncated
           5 "ab漢字x漢\nabcd漢x\nabcde漢x\nabcde\tx\nabcd"
           (propertize " " 'display '(space :width 4)) "x漢\n")))
    ("hscroll-numbers"
     . ,(lambda ()
          (setq display-line-numbers t)
          (posn-grid-truncated 5 "abcdefgh\nab\n\nabc")))
    ("truncate"
     . ,(lambda () (posn-grid-truncated 0 (make-string 200 ?a) "\nb\n")))
    ("margin"
     . ,(lambda ()
          (insert "abcdef\nghi\n")
          (set-window-margins nil 3 2)))
    ("margin-strings"
     . ,(lambda ()
          (insert "abcdef\nghi\nj\nk\n")
          (set-window-margins nil 6 5)
          (put-text-property 1 2 'display '((margin left-margin) "MM"))
          (put-text-property
           9 10 'display
           (list '(margin left-margin)
                 (concat "a" (propertize "bc" 'face 'bold)
                         (propertize "X" 'display "in") "d")))
          (put-text-property 3 4 'display '((margin right-margin) "R漢"))
          (put-text-property 11 12 'display
                             '((margin right-margin) "long string"))
          (overlay-put
           (make-overlay 14 14) 'before-string
           (propertize " " 'display '((margin right-margin) "OV")))))
    ("margin-order"
     . ,(lambda ()
          (let ((show (lambda (margin string)
                        (propertize " " 'display (list (list 'margin margin) string)))))
            (insert (funcall show 'left-margin "A") (funcall show 'left-margin "BC")
                    (funcall show 'right-margin "D") (funcall show 'right-margin "EF")
                    "at the start\n"
                    (funcall show 'left-margin "G") "x"
                    (funcall show 'left-margin "HI") "start and middle\n"))
          (set-window-margins nil 6 5)))
    ("header"
     . ,(lambda ()
          (setq header-line-format "HEAD")
          (insert "abcdef\nghi\n")))
    ("wrap" . ,(lambda () (insert (make-string 200 ?a) "\nb\n")))
    ("word-wrap"
     . ,(lambda ()
          (visual-line-mode 1)
          (dotimes (_ 40) (insert "word "))
          (insert "\nb\n")))
    ("face"
     . ,(lambda ()
          (insert (propertize "abc\nde\n" 'face
                              '(:background "red" :extend t))
                  "x\n")))
    ("right-to-left"
     . ,(lambda () (insert "שלום abc\nghi דג\n\nabc שלום\nשלום")))
    ("right-to-left-wrap"
     . ,(lambda ()
          (dotimes (_ 40) (insert "שלום "))
          (insert "\nשלום")))
    ("right-to-left-truncate"
     . ,(lambda ()
          (setq truncate-lines t)
          (dotimes (_ 40) (insert "שלום "))
          (insert "\nשלום\n")))
    ("right-to-left-numbers"
     . ,(lambda ()
          (setq display-line-numbers t)
          (insert "שלום abc\nghi\n")))
    ;; A tab between left-to-right words in such a paragraph has the wrong
    ;; bidi level, which is a different subject.
    ("right-to-left-tab" . ,(lambda () (insert "של\tום\nabc\n")))
    ("right-to-left-display"
     . ,(lambda () (insert "של" (propertize "X" 'display "string") "ום\n")))
    ("mixed" . ,(lambda () (insert "abc שלום def\nx\n")))
    ("empty" . ignore)))

(defun posn-grid-ask ()
  (dolist (case posn-grid-cases)
    (posn-grid-ask-all (car case) (cdr case)))
  (let ((mouse-prefer-closest-glyph t))
    (posn-grid-ask-all
     "closest" (lambda () (insert "ab\tcd\t\n\tx\nlonger\tq\nlast")))))

(defun posn-grid-read-clicks (ready)
  "Record six clicks, on both sides of the rows, once READY exists."
  (posn-grid-show (lambda () (insert "שלום abc\nab\tcd\n")))
  (xterm-mouse-mode 1)
  (redisplay t)
  (write-region "" nil ready nil 'silent)
  (let ((count 0))
    (while (< count 6)
      (let ((event (read-key)))
        (when (eq (car-safe event) 'mouse-1)
          (setq count (1+ count))
          (let ((posn (copy-sequence (event-start event))))
            (setcar (nthcdr 3 posn) 0)
            (posn-grid-emit 'click (posn-grid-plain posn))))))))

(run-with-timer
 0 nil
 (lambda ()
   (condition-case err
       (let ((ready (getenv "POSN_GRID_READY")))
         (if ready (posn-grid-read-clicks ready) (posn-grid-ask)))
     (error (posn-grid-emit 'error err)))
   (let ((coding-system-for-write 'utf-8-unix))
     (write-region (concat (mapconcat #'identity (nreverse posn-grid-lines) "\n")
                           "\nPOSN-GRID-DONE\n")
                   nil (getenv "POSN_GRID_OUT") nil 'silent))
   (kill-emacs 0)))
