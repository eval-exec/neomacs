;;; start.el --- run Neomacs as EWM on virtual outputs  -*- lexical-binding: t; -*-

;; The daemon loads this file at startup (tests/ewm_headless.rs). The session
;; checks are EWM's own, tests/ewm-live-tests.el in its checkout.

(defconst ewm-headless-source (file-name-as-directory (getenv "NEOMACS_EWM_SOURCE")))
(push (expand-file-name "lisp" ewm-headless-source) load-path)
(push (getenv "NEOMACS_EWM_MODULE_DIR") load-path)

(require 'ewm)
(ewm-start-module)
(load (expand-file-name "tests/ewm-live-tests.el" ewm-headless-source) nil t)

;; The headless backend draws nothing, so there is no screenshot to keep.
(fset 'ewm-live-tests--shot #'ignore)

(defun ewm-headless-other-frame ()
  "The frame EWM shows on the output the checks' frame is not on."
  (let ((home (ewm--frame-output ewm-live-tests--frame)))
    (ewm-output-active-frame
     (car (seq-find (lambda (info) (not (equal (car info) home))) ewm--output-info)))))

(defun ewm-headless-focus (frame)
  "Let EWM focus FRAME; return the frames that then say they have focus."
  (ewm-live-tests--focus-frame frame)
  (ewm-live-tests--wait (lambda () (eq (frame-focus-state frame) t)))
  (seq-filter (lambda (f) (eq (frame-focus-state f) t))
              (seq-filter #'display-graphic-p (frame-list))))

(defun ewm-headless-focus-moves ()
  "Focus goes to the other output's frame and back, one frame has it at a time."
  (let ((home ewm-live-tests--frame) (away (ewm-headless-other-frame)))
    (list (equal (ewm-headless-focus away) (list away))
          (eq (selected-frame) away)
          (equal (ewm-headless-focus home) (list home))
          (eq (selected-frame) home))))

(defun ewm-headless-selections (text)
  "Put TEXT on the clipboard and TEXT reversed in the primary selection, read both."
  (ewm-live-tests--focus)
  (gui-set-selection 'CLIPBOARD text)
  (gui-set-selection 'PRIMARY (reverse text))
  (list (gui-get-selection 'CLIPBOARD 'UTF8_STRING)
        (gui-get-selection 'PRIMARY 'UTF8_STRING)))

(defun ewm-headless-child-frame ()
  "A child frame: whether it shows, its place, and the toplevels EWM got for it."
  (ewm-live-tests--focus)
  (let* ((parent ewm-live-tests--frame)
         (toplevels (lambda () (length (ewm-get-strip-frame-ids (ewm--frame-output parent)))))
         (before (funcall toplevels))
         (child (make-frame `((parent-frame . ,parent) (left . 60) (top . 40)
                              (width . 20) (height . 4) (minibuffer . nil)))))
    (unwind-protect
        (progn
          (redisplay t)
          ;; A toplevel would reach EWM with the events of the next frame it gets.
          (let ((next (make-frame)))
            (ewm-live-tests--wait (lambda () (frame-parameter next 'ewm-surface-id)))
            (prog1 (list (frame-visible-p child) (frame-position child)
                         (- (funcall toplevels) before 1))
              (delete-frame next t))))
      (delete-frame child t))))

;;; start.el ends here
