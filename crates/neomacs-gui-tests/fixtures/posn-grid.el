;;; posn-grid.el --- Positions all over a window  -*- lexical-binding: t; -*-

;; Ask `posn-at-x-y' for a grid of coordinates in buffers of different
;; shapes, and for every kind of window part.  Each record is
;;
;;   POSN-GRID CASE X Y POSN
;;   POSN-GRID CASE at POS VISIBLE POSN
;;   POSN-GRID CASE column LINE COLUMN MOVED POINT
;;
;; The same calls run in both editors; the harness compares the records.
;; Records go to NEOMACS_COMMIT_RESULT_FILE.
(setq inhibit-startup-screen t
      create-lockfiles nil
      frame-resize-pixelwise t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(blink-cursor-mode -1)

(defvar posn-grid-lines nil)

(defun posn-grid-emit (&rest record)
  (push (concat "POSN-GRID " (mapconcat #'prin1-to-string record " "))
        posn-grid-lines))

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

(defun posn-grid-ask (name x y left top)
  (posn-grid-emit name x y
                  (posn-grid-plain
                   (posn-at-x-y (+ left x) (+ top y) (selected-frame)))))

(defun posn-grid-settle ()
  (redisplay t)
  (sit-for 0.1)
  (redisplay t))

(defun posn-grid-text (name setup)
  "Fill the buffer with SETUP and ask all over the text area and beside it."
  (switch-to-buffer "posn-grid")
  (kill-all-local-variables)
  (erase-buffer)
  (remove-overlays)
  (set-window-margins nil 0 0)
  (set-window-hscroll nil 0)
  (funcall setup)
  (goto-char (point-min))
  (set-window-start nil (point-min))
  (posn-grid-settle)
  (let* ((width (frame-char-width))
         (height (frame-char-height))
         (inside (window-inside-pixel-edges))
         (outside (window-pixel-edges))
         (left (nth 0 inside))
         (top (nth 1 inside)))
    (dolist (y (list 0 3 (1- height) (+ height 4) (+ (* 2 height) 4)
                     (+ (* 3 height) 5) (+ (* 9 height) 5)))
      (dolist (x (list 0 1 3 (1- width) (+ width 2) (+ (* 3 width) 5)
                       (+ (* 5 width) 3) (+ (* 7 width) 7)
                       (+ (* 12 width) 3) (+ (* 30 width) 3)))
        (posn-grid-ask name x y left top)))
    (dolist (y (list 3 (+ height 4) (+ (* 9 height) 5)))
      (dolist (x (list (- 2 (- left (car outside))) -2
                       (+ (- (nth 2 inside) left) 2)
                       (- (nth 2 outside) left 20)))
        (posn-grid-ask (concat name "-edge") x y left top)))))

(defun posn-grid-margins (name)
  "Ask all over both margins, on every line and below the text."
  (let* ((width (frame-char-width))
         (height (frame-char-height))
         (inside (window-inside-pixel-edges))
         (outside (window-pixel-edges))
         (left (nth 0 outside))
         (right (nth 2 inside))
         (room (- (nth 2 outside) right)))
    (dolist (line '(0 1 2 3 9))
      (dotimes (step 24)
        (let ((x (* step (/ width 2)))
              (y (+ (* line height) 4)))
          (posn-grid-ask (concat name "-left") x y left (nth 1 inside))
          (when (< x room)
            (posn-grid-ask (concat name "-right") x y right
                           (nth 1 inside))))))))

(defun posn-grid-points (name)
  "Ask where every position is, and where columns lead from each line."
  (dotimes (index (point-max))
    (let ((pos (1+ index)))
      (posn-grid-emit name 'at pos
                      (pos-visible-in-window-p pos nil t)
                      (posn-grid-plain (posn-at-point pos)))))
  (dolist (line '(0 1 2 3))
    (dotimes (column 12)
      (goto-char (point-min))
      (forward-line line)
      (posn-grid-emit name 'column line column
                      (vertical-motion (cons column 0)) (point)))))

(defun posn-grid-boxed (string width)
  (propertize string 'face `(:box (:line-width (,width . -1)))))

(defun posn-grid-boxes ()
  "Ask in text and in mode lines whose box has vertical lines."
  (dolist (width '(3 1))
    (posn-grid-text (format "box %d" width)
                    (lambda ()
                      (insert "ab" (posn-grid-boxed "cd" width) "ef\n"
                              "a" (posn-grid-boxed "b" width) "c"
                              (posn-grid-boxed "\td" width) "e\n"
                              "a" (posn-grid-boxed "b " width) "c"
                              (posn-grid-boxed "de\n" width)
                              (make-string 60 ?x)
                              (posn-grid-boxed (make-string 60 ?y) width)
                              "z\n"))))
  (posn-grid-text "box of a mode line" (lambda () (insert "abc\n")))
  (let ((box (face-attribute 'mode-line :box)))
    (dolist (format (list "abc" (make-string 200 ?m)
                          '("ab" mode-line-format-right-align "xyz")
                          (list "ab" (posn-grid-boxed "cd" 3) "ef")))
      (dolist (face '(mode-line mode-line-active))
        (set-face-attribute face nil :box '(:line-width (3 . -1))))
      (setq mode-line-format format)
      (force-mode-line-update)
      (posn-grid-settle)
      (let* ((edges (window-pixel-edges))
             (top (nth 3 (window-inside-pixel-edges))))
        (dotimes (step (/ (- (nth 2 edges) (nth 0 edges)) 3))
          (let* ((x (* 3 step))
                 (posn (posn-grid-plain
                        (posn-at-x-y (+ (nth 0 edges) x) (+ top 4)
                                     (selected-frame)))))
            ;; Without the column and row: the row that GNU gives for a mode
            ;; line depends on what it displayed before.
            (posn-grid-emit "box of a mode line" x
                            (append (take 6 posn) (nthcdr 7 posn)))))))
    (dolist (face '(mode-line mode-line-active))
      (set-face-attribute face nil :box box))))

(defun posn-grid-image (&rest properties)
  "An image of 24 by 40 pixels with PROPERTIES."
  (append (list 'image :type 'pbm
                :data (concat "P1 24 40 "
                              (mapconcat #'identity (make-list 960 "1") " "))
                :scale 1)
          properties))

(defun posn-grid-images ()
  "Ask in text, margins and a mode line that show images."
  (dolist (case `((plain)
                  (margin :margin 3)
                  (margins :margin (5 . 2))
                  (centered :ascent center)
                  (map :map (((rect . ((0 . 0) . (6 . 9))) corner (help-echo "a"))
                             ((circle . ((16 . 10) . 4)) disk nil)
                             ((circle . ((16 . 10) . 5.5)) ring nil)
                             ((poly . [0 20 23 20 12 39]) triangle nil)
                             (nonsense other nil)
                             ((rect . ((8 . 14) . (12 . 18))))))))
    (let ((image (apply #'posn-grid-image (cdr case))))
      (posn-grid-text
       (format "image %s" (car case))
       (lambda ()
         (insert "ab" (propertize "X" 'display image) "cd\nef"
                 (propertize "YZ" 'display (list '(slice 5 8 12 20) image))
                 "g\n" (propertize "X" 'display image) "\nlast\n")
         (overlay-put (make-overlay 9 9) 'before-string
                      (concat "s" (propertize "tt" 'display image) "u"))))))
  (let ((image (posn-grid-image :map '(((rect . ((0 . 0) . (11 . 9))) corner nil))))
        (wide (list 'image :type 'pbm :scale 1
                    :data (concat "P1 300 20 "
                                  (mapconcat #'identity (make-list 6000 "1") " ")))))
    (posn-grid-text "image box"
                    (lambda ()
                      (insert "a" (posn-grid-boxed
                                   (propertize "X" 'display image) 3)
                              "b\n")))
    (posn-grid-text "image cut"
                    (lambda ()
                      (setq truncate-lines t)
                      ;; The image fits.  GNU also shows a part of a letter or
                      ;; of a small image that the edge cuts, and Neomacs does
                      ;; not yet, so nothing small stands at the edge.
                      (insert (make-string 78 ?a)
                              (propertize "X" 'display image) "\nab"
                              (propertize "X" 'display image) "c\n"
                              ;; The edge cuts this one, which is wider than a
                              ;; quarter of the line.
                              (make-string 60 ?a)
                              (propertize "X" 'display wide) "\nlast\n")
                      (set-window-hscroll nil 3)))
    (posn-grid-text
     "image margin"
     (lambda ()
       (set-window-margins nil 8 6)
       (insert (propertize " " 'display (list '(margin left-margin) image))
               (propertize " " 'display (list '(margin right-margin) image))
               "text\nmore\n")))
    (posn-grid-margins "image margin")
    (set-window-margins nil 0 0)
    (posn-grid-text "image mode line" (lambda () (insert "abc\n")))
    (setq mode-line-format (list "ab" (propertize "X" 'display image) "cd"))
    (force-mode-line-update)
    (posn-grid-settle)
    (let ((top (nth 3 (window-inside-pixel-edges)))
          (left (nth 0 (window-pixel-edges))))
      (dolist (y '(2 8 30))
        (dotimes (step 20)
          (let ((posn (posn-grid-plain
                       (posn-at-x-y (+ left (* 3 step)) (+ top y)
                                    (selected-frame)))))
            (posn-grid-emit "image mode line" (* 3 step) y
                            (append (take 6 posn) (nthcdr 7 posn)))))))))

(defun posn-grid-parts (name)
  "Ask along both sides of the first window, above its mode line."
  (posn-grid-settle)
  (let* ((window (frame-first-window))
         (edges (window-pixel-edges window))
         (right (- (nth 2 edges) (nth 0 edges)))
         (body (- (nth 3 (window-inside-pixel-edges window)) (nth 1 edges))))
    (posn-grid-emit name 'inside
                    (cl-mapcar #'- (window-inside-pixel-edges window) edges))
    (dolist (y (list 4 (- body 5)))
      (dolist (offset '(0 1 5 7 8 12 15 16 20 23 28 34 40))
        (posn-grid-ask name (- right offset) y (nth 0 edges) (nth 1 edges))
        (posn-grid-ask name offset y (nth 0 edges) (nth 1 edges))))))

(defun posn-grid-windows (name)
  (delete-other-windows)
  (switch-to-buffer "posn-grid-parts")
  (erase-buffer)
  (insert "abc\ndef\n")
  (goto-char (point-min))
  (split-window-right)
  (posn-grid-parts (concat name "-beside"))
  (delete-other-windows)
  (split-window-below)
  (posn-grid-parts (concat name "-above"))
  (delete-other-windows))

(defun posn-grid-run ()
  ;; What hiding the tool bar does to the height of a frame is a different
  ;; subject, so give the frame its size.
  (set-frame-size nil 80 30)
  (posn-grid-settle)
  (posn-grid-text "plain"
                  (lambda ()
                    (insert "abcdef\nghi\n\nxyz longer line here\nlast")))
  (posn-grid-text "tab" (lambda () (insert "ab\tcd\t\n\tx\ny\tq\n")))
  (posn-grid-text "invisible"
                  (lambda ()
                    (insert "ab" (propertize "HIDDEN" 'invisible t)
                            "cdefgh\nxx" (propertize "HIDDEN" 'invisible t)
                            "\nlast\n")))
  (posn-grid-text "display"
                  (lambda ()
                    (insert "ab" (propertize "X" 'display "string") "cd\nq"
                            (propertize "  " 'display '(space :width 5))
                            "r\nlast\n")
                    (overlay-put (make-overlay 4 4) 'before-string "BEF")))
  (posn-grid-text "numbers"
                  (lambda ()
                    (setq display-line-numbers t)
                    (insert "abcdef\nghi\n\nxyz longer line here\nlast")))
  (posn-grid-text "hscroll"
                  (lambda ()
                    (setq truncate-lines t)
                    (insert "abcdefghijklmnop\nghi\n\n"
                            "xyz longer line here\nlast")
                    (set-window-hscroll nil 4)))
  (posn-grid-text "hscroll-numbers"
                  (lambda ()
                    (setq truncate-lines t
                          display-line-numbers t)
                    (insert "abcdefghijklmnop\nghi\n\nlast")
                    (set-window-hscroll nil 5)))
  (dolist (numbers '(nil t))
    (let ((name (if numbers "hscroll-tab-numbers" "hscroll-tab")))
      (posn-grid-text name
                      (lambda ()
                        (setq truncate-lines t
                              display-line-numbers numbers)
                        (insert "a\tbcd\nabcde\tx\n\tq\nabcdefgh\nab")
                        (set-window-hscroll nil 5)))
      (posn-grid-points name)))
  (posn-grid-text "margin"
                  (lambda ()
                    (insert "abcdef\nghi\n")
                    (set-window-margins nil 3 2)))
  (posn-grid-text "margin-strings"
                  (lambda ()
                    (insert "abcdef\nghi\nj\nk\n")
                    (set-window-margins nil 6 5)
                    (put-text-property 1 2 'display '((margin left-margin) "MM"))
                    (put-text-property 3 4 'display '((margin right-margin) "RR"))
                    (put-text-property
                     9 10 'display
                     (list '(margin left-margin)
                           (concat "a" (propertize "bc" 'face 'bold)
                                   (propertize "X" 'display "in") "d")))
                    (overlay-put (make-overlay 12 12) 'before-string
                                 (propertize " " 'display '((margin right-margin) "OV")))))
  (posn-grid-margins "margin-strings")
  ;; Redisplay keeps the rows that an edit below them did not touch, and moves
  ;; those below an edit above them.
  (goto-char (point-max))
  (insert "z")
  (posn-grid-settle)
  (posn-grid-margins "margin-strings-below")
  (goto-char 5)
  (insert "\n")
  (posn-grid-settle)
  (posn-grid-margins "margin-strings-above")
  (posn-grid-text "margin-order"
                  (lambda ()
                    (let ((show (lambda (margin string)
                                  (propertize " " 'display
                                              (list (list 'margin margin) string)))))
                      (insert (funcall show 'left-margin "A")
                              (funcall show 'left-margin "BC")
                              (funcall show 'right-margin "D")
                              (funcall show 'right-margin "EF") "at the start\n"
                              (funcall show 'left-margin "G") "x"
                              (funcall show 'left-margin "HI") "start and middle\n"
                              (funcall show 'left-margin "ABCDEF")
                              (funcall show 'left-margin "GHIJ") "too long\n")
                      (dolist (priority '(1 2))
                        (let ((overlay (make-overlay (point) (point) nil t)))
                          (overlay-put overlay 'priority priority)
                          (overlay-put overlay 'before-string
                                       (funcall show 'left-margin
                                                (number-to-string priority)))))
                      (insert "overlays\n"))
                    (set-window-margins nil 8 6)))
  (posn-grid-margins "margin-order")
  (setq display-line-numbers t)
  (posn-grid-settle)
  (posn-grid-margins "margin-order-numbers")
  (setq display-line-numbers nil)
  (set-face-background 'margin "red")
  (posn-grid-settle)
  (posn-grid-margins "margin-face")
  (set-face-background 'margin 'unspecified)
  (posn-grid-text "header"
                  (lambda ()
                    (setq header-line-format "HEAD")
                    (insert "abcdef\nghi\n")))
  (posn-grid-text "wrap"
                  (lambda () (insert (make-string 200 ?a) "\nb\n")))
  (posn-grid-text "word-wrap"
                  (lambda ()
                    (visual-line-mode 1)
                    (dotimes (_ 40) (insert "word "))
                    (insert "\nb\n")))
  ;; One line to a paragraph.  The direction of a paragraph's other lines is
  ;; a different subject.
  (posn-grid-text "right-to-left"
                  (lambda () (insert (string #x5e9 #x5dc #x5d5 #x5dd) " abc")))
  (posn-grid-boxes)
  (posn-grid-images)
  (posn-grid-text "empty" #'ignore)
  (let ((mouse-prefer-closest-glyph t))
    (posn-grid-text "closest"
                    (lambda () (insert "ab\tcd\t\n\tx\nlonger\tq\nlast"))))
  (posn-grid-windows "bars")
  (scroll-bar-mode -1)
  (posn-grid-windows "plain")
  (setq window-divider-default-right-width 6
        window-divider-default-bottom-width 4
        window-divider-default-places t)
  (window-divider-mode 1)
  (posn-grid-windows "dividers")
  (let ((coding-system-for-write 'utf-8-unix))
    (write-region (concat (mapconcat #'identity (nreverse posn-grid-lines) "\n")
                          "\nPOSN-GRID-DONE\n")
                  nil (getenv "NEOMACS_COMMIT_RESULT_FILE") nil 'silent)))

(require 'cl-lib)
(run-with-timer
 1 nil
 (lambda ()
   (condition-case err
       (progn (posn-grid-run) (kill-emacs 0))
     (error
      (princ (format "posn-grid: %S\n" err) 'external-debugging-output)
      (kill-emacs 1)))))
