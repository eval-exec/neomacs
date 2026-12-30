;;; bidi-lines.el --- Directions of lines and paragraphs  -*- lexical-binding: t; coding: utf-8 -*-

;; Show buffers with right-to-left paragraphs and record, for each line, the
;; side it stands on, and for the characters of small buffers, where they and
;; the cursor are.  Each record is
;;
;;   BIDI-LINES CASE KIND VALUE...
;;
;; The same calls run in both editors; the harness compares the records.
;; Records go to NEOMACS_COMMIT_RESULT_FILE.
(setq inhibit-startup-screen t
      create-lockfiles nil
      frame-resize-pixelwise t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(blink-cursor-mode -1)

(defvar bidi-lines-records nil)

(defun bidi-lines-emit (&rest record)
  (push (concat "BIDI-LINES " (mapconcat #'prin1-to-string record " "))
        bidi-lines-records))

(defun bidi-lines-settle ()
  (redisplay t)
  (sit-for 0.1)
  (redisplay t))

(defun bidi-lines-sides ()
  "The side each line from the window start stands on."
  (save-excursion
    (goto-char (window-start))
    (let ((middle (/ (window-body-width nil t) 2)) sides done)
      (while (not done)
        (let ((x (car (posn-x-y (posn-at-point (point))))))
          (push (cond ((null x) 'hidden) ((> x middle) 'right) (t 'left))
                sides))
        (setq done (or (/= 0 (forward-line 1))
                       (and (eobp) (not (bolp))))))
      (nreverse sides))))

(defun bidi-lines-directions ()
  "What `current-bidi-paragraph-direction' answers for each line."
  (save-excursion
    (goto-char (point-min))
    (let (directions done)
      (while (not done)
        (push (current-bidi-paragraph-direction) directions)
        (setq done (or (/= 0 (forward-line 1))
                       (and (eobp) (not (bolp))))))
      (nreverse directions))))

(defun bidi-lines-places (name)
  "Where each character and the cursor on it are."
  (dolist (position (number-sequence (window-start) (point-max)))
    (goto-char position)
    (redisplay t)
    (let* ((posn (posn-at-point position))
           (at (posn-x-y posn))
           (cursor (window-cursor-info)))
      (bidi-lines-emit name 'at position (car at) (cdr (posn-col-row posn))
                       'back (posn-point (posn-at-x-y (car at) (+ 2 (cdr at))))
                       'cursor (and cursor (aref cursor 1))))))

(defvar bidi-lines-reordered-apart
  '("invisible" "before-string" "formfeed-text")
  "Cases whose lines stand where GNU has them, but not all their characters.
GNU orders the text of a string apart from the buffer text around it, and
the two glyphs of a control character as one character.")

(defun bidi-lines-case (name text &optional setup)
  "Show TEXT after SETUP and record everything about it."
  (switch-to-buffer "bidi-lines")
  (widen)
  (kill-all-local-variables)
  (erase-buffer)
  (remove-overlays)
  (insert text)
  (goto-char (point-min))
  (set-window-start nil (point-min))
  (when setup (funcall setup))
  (bidi-lines-settle)
  (bidi-lines-emit name 'sides (bidi-lines-sides))
  (bidi-lines-emit name 'directions (bidi-lines-directions))
  (when (and (< (buffer-size) 60)
             (not (member name bidi-lines-reordered-apart)))
    (bidi-lines-places name)))

(defun bidi-lines-more (name change)
  "Record the sides after CHANGE to the buffer or window of the last case.
Not the directions: GNU's `current-bidi-paragraph-direction' can answer from
a paragraph start cached before an edit."
  (funcall change)
  (bidi-lines-settle)
  (bidi-lines-emit name 'sides (bidi-lines-sides)))

(defun bidi-lines-run ()
  (set-frame-size nil 80 30)
  (bidi-lines-settle)
  (bidi-lines-case "rtl-then-latin" "שלום abc\nghi\n123\nend\n")
  (bidi-lines-case "latin-then-rtl" "abc\nשלום\n123\n")
  (bidi-lines-case "neutral-then-rtl" "123\n...\nשלום\nabc\n")
  (bidi-lines-case "paras" "שלום\nabc\n\n123\n\nabc\nשלום\n\n456\n\nשלום\n")
  (bidi-lines-case "blank-first" "\n\nשלום\nabc\n")
  (bidi-lines-case "blank-run" "שלום\n\n  \n\t\n\nabc\n")
  (bidi-lines-case "start-mid" "שלום\nghi\njkl\n" (lambda () (forward-line 1) (set-window-start nil (point))))
  (bidi-lines-case "start-neutral" "שלום\n\n123\nx\n\n789\n" (lambda () (forward-line 1) (set-window-start nil (point))))
  (bidi-lines-case "start-neutral2" "שלום\n\n123\n\n789\n" (lambda () (forward-line 2) (set-window-start nil (point))))
  (bidi-lines-case "re-line" "שלום\nghi\n123\nabc\n456\n" (lambda () (setq bidi-paragraph-start-re "^" bidi-paragraph-separate-re "^")))
  (bidi-lines-case "re-star" "שלום\nghi\n* 123\n* abc\nשלום\n" (lambda () (setq bidi-paragraph-start-re "^\\*" bidi-paragraph-separate-re "^$")))
  (bidi-lines-case "re-star-only-start" "abc\n* שלום\nghi\n* 12\n" (lambda () (setq bidi-paragraph-start-re "^\\*")))
  (bidi-lines-case "isolate" (concat (string #x2067) "שלום" (string #x2069) " abc\nghi\n"))
  (bidi-lines-case "isolate2" (concat (string #x2066) "abc" (string #x2069) " שלום\nghi\n"))
  (bidi-lines-case "rlm" (concat (string #x200f) "abc\nghi\n"))
  (bidi-lines-case "lrm" (concat (string #x200e) "שלום\nghi\n"))
  (bidi-lines-case "display" (concat (propertize "abc" 'display "xyz") "שלום\nghi\n"))
  (bidi-lines-case "display2" (concat (propertize "123" 'display "שלום") "abc\nghi\n"))
  (bidi-lines-case "display-last" (concat "abc" (propertize "XYZ" 'display "R") "def"))
  (bidi-lines-case "invisible" (concat (propertize "abc" 'invisible t) "שלום\nghi\n"))
  (bidi-lines-case "before-string" "123\nabc\n" (lambda () (overlay-put (make-overlay 1 1) 'before-string "שלום")))
  (bidi-lines-case "lnum" "שלום abc\nghi" (lambda () (setq display-line-numbers t)))
  (bidi-lines-case "lnum-blank" "שלום\n\nabc" (lambda () (setq display-line-numbers t)))
  (bidi-lines-case "trunc" "שלום abc\nghi\n" (lambda () (setq truncate-lines t)))
  (bidi-lines-case "ltr" "שלום abc\nghi\n" (lambda () (setq bidi-paragraph-direction 'left-to-right)))
  (bidi-lines-case "rtl" "abc\nghi\n" (lambda () (setq bidi-paragraph-direction 'right-to-left)))
  (bidi-lines-case "off" "שלום abc\nghi\n" (lambda () (setq bidi-display-reordering nil)))
  (bidi-lines-case "narrow" "שלום\nghi\njkl\n" (lambda () (forward-line 1) (narrow-to-region (point) (point-max)) (set-window-start nil (point))))
  (bidi-lines-case "eob-blank" "שלום\n\n")
  (bidi-lines-case "eob-no-newline" "שלום\nghi")
  (bidi-lines-case "formfeed" "שלום\nabc\n\f\nabc\n")
  (bidi-lines-case "formfeed-text" "שלום\n\fabc\nabc\n")
  (bidi-lines-case "edit" "123\nghi\njkl\n\nabc\n")
  (bidi-lines-more "edit-1" (lambda () (goto-char 1) (insert "ש") (goto-char (point-max))))
  (bidi-lines-more "edit-2" (lambda () (goto-char 1) (insert "a") (goto-char (point-max))))
  (bidi-lines-more "edit-3" (lambda () (goto-char 1) (delete-char 2) (goto-char (point-max))))
  (bidi-lines-more "edit-join" (lambda () (goto-char (point-min)) (search-forward "\n\n") (delete-char -1)))
  (bidi-lines-more "edit-split" (lambda () (goto-char (point-min)) (forward-line 1) (insert "\n")))
  (bidi-lines-case "scroll" (concat "שלום\n" (mapconcat (lambda (i) (format "line %d" i)) (number-sequence 1 60) "\n") "\n"))
  (bidi-lines-more "scroll-1" (lambda () (scroll-up 5)))
  (bidi-lines-more "scroll-2" (lambda () (scroll-up 20)))
  (bidi-lines-more "scroll-3" (lambda () (scroll-down 22)))
  (bidi-lines-case "empty-line" "abc\n\nde\n"
                   (lambda () (setq bidi-paragraph-direction 'right-to-left)))
  (bidi-lines-case "filled" "שלום abc\n\nde\n"
                   (lambda ()
                     (setq bidi-paragraph-direction 'right-to-left)
                     (overlay-put (make-overlay (point-min) (point-max)) 'face
                                  '(:background "gray80" :extend t))))
  (let ((coding-system-for-write 'utf-8-unix))
    (write-region (concat (mapconcat #'identity (nreverse bidi-lines-records)
                                     "\n")
                          "\nBIDI-LINES-DONE\n")
                  nil (getenv "NEOMACS_COMMIT_RESULT_FILE") nil 'silent)))

(run-with-timer
 1 nil
 (lambda ()
   (condition-case err
       (progn (bidi-lines-run) (kill-emacs 0))
     (error
      (princ (format "bidi-lines: %S\n" err) 'external-debugging-output)
      (kill-emacs 1)))))
