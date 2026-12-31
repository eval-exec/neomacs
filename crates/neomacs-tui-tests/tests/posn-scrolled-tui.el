;;; posn-scrolled-tui.el --- Positions in lines scrolled sideways  -*- lexical-binding: t; coding: utf-8 -*-

;; For lines that begin left of the window, with and without line numbers, ask
;;
;;   CASE at POS POSN VISIBLE      where each position is
;;   CASE xy X Y POSN              what each cell means
;;   CASE vm FROM COL LINES ...    where `vertical-motion' stops for a column
;;
;; The same calls run in both editors; the test compares the records.
(setq inhibit-startup-screen t
      create-lockfiles nil
      auto-hscroll-mode nil)
(menu-bar-mode -1)

(defvar posn-scrolled-lines nil)

(defun posn-scrolled-emit (&rest record)
  (push (mapconcat #'prin1-to-string record " ") posn-scrolled-lines))

(defun posn-scrolled-plain (posn)
  "What POSN says, without the window and the time."
  (and posn
       (let ((string (posn-string posn)))
         (list (posn-point posn) (posn-x-y posn) (posn-col-row posn)
               (posn-actual-col-row posn)
               (nth 8 posn) (nth 9 posn)
               (and string
                    (cons (substring-no-properties (car string))
                          (cdr string)))))))

(defun posn-scrolled-ask (name text numbers hscroll)
  (switch-to-buffer (generate-new-buffer "posn-scrolled"))
  (setq truncate-lines t
        display-line-numbers numbers)
  (insert text)
  (goto-char (point-min))
  (set-window-start nil (point-min))
  (set-window-hscroll nil hscroll)
  (redisplay t)
  (let ((case (list name numbers hscroll)))
    (dotimes (index (point-max))
      (let ((pos (1+ index)))
        (posn-scrolled-emit case 'at pos
                            (posn-scrolled-plain (posn-at-point pos))
                            (pos-visible-in-window-p pos nil t))))
    (dotimes (y 6)
      (dotimes (x 18)
        (posn-scrolled-emit case 'xy x y
                            (posn-scrolled-plain (posn-at-x-y x y)))))
    (dolist (line '(0 1 2 3))
      (goto-char (point-min))
      (forward-line line)
      (let ((from (point)))
        (dotimes (column 12)
          (dolist (lines '(0 1))
            (goto-char from)
            (let ((moved (vertical-motion (cons column lines))))
              (posn-scrolled-emit case 'vm from column lines
                                  moved (point)))))))))

(defconst posn-scrolled-cases
  `(("plain" . "abcdefgh\nabcdefghij\nabc\nabcdef\n\nab")
    ("tab" . "a\tbcd\nabcde\tx\nabcdef\tx\n\tq\n")
    ("wide" . "ab漢字x漢\nabcd漢x\nabcde漢x\n漢字漢字\n")
    ("control" . "abc\C-ax\nabcd\C-ax\nabcde\C-ax\nabcdef\C-ax\n")
    ("string" . ,(concat "abcde" (propertize "XY" 'display "pq") "z\n"
                         "abcdef" (propertize "XY" 'display "p\tq") "z\n"
                         "abcdefghi\n"))))

(run-with-timer
 0 nil
 (lambda ()
   (condition-case err
       (dolist (numbers '(nil t))
         (dolist (hscroll '(1 3 5))
           (dolist (case posn-scrolled-cases)
             (posn-scrolled-ask (car case) (cdr case) numbers hscroll))))
     (error (posn-scrolled-emit 'error err)))
   (let ((coding-system-for-write 'utf-8-unix))
     (write-region (concat (mapconcat #'identity (nreverse posn-scrolled-lines) "\n")
                           "\nPOSN-GRID-DONE\n")
                   nil (getenv "POSN_GRID_OUT") nil 'silent))
   (kill-emacs 0)))
