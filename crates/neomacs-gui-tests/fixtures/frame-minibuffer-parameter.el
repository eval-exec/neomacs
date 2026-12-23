;;; frame-minibuffer-parameter.el --- minibuffer-less frame parity fixture -*- lexical-binding: t; -*-

;; GNU `x-create-frame' resolves the `minibuffer' parameter through
;; `make_frame_without_minibuffer' (src/xfns.c:4980-4992, src/frame.c:1319-1360):
;; nil and `none' use `default-minibuffer-frame', creating one with
;; `make-initial-minibuffer-frame' when none is live; a window must be a live
;; minibuffer window; anything else gives the frame its own minibuffer.
;; Deleting the default minibuffer frame hands the role on
;; (src/frame.c:3036-3091).

(setq inhibit-startup-screen t)
(defun mp--frame (&rest params)
  (make-frame (append '((visibility . nil) (width . 40) (height . 10)) params)))
(defun mp--try (thunk)
  (condition-case err (funcall thunk) (error (list 'error (car err) (cadr err)))))
(defun mp--describe (f)
  "Who owns F's minibuffer: own, initial, other."
  (let ((owner (window-frame (minibuffer-window f))))
    (list :minibuffer-owner (cond ((eq owner f) 'own)
                                  ((eq owner mp--initial) 'initial)
                                  (t 'other))
          :parameter (let ((p (frame-parameter f 'minibuffer)))
                       (cond ((windowp p) (if (eq p (minibuffer-window f)) 'its-window 'a-window))
                             (t p)))
          :buffer (buffer-name (window-buffer (minibuffer-window f))))))
(defvar mp--initial nil)
(run-at-time
 1.0 nil
 (lambda ()
   (setq mp--initial (selected-frame))
   (let* ((rows nil)
          (row (lambda (name value) (push (list name value) rows))))
     (funcall row "default-minibuffer-frame at start"
              (if (eq default-minibuffer-frame mp--initial) 'initial default-minibuffer-frame))
     (funcall row "minibuffer nil"
              (mp--try (lambda () (mp--describe (mp--frame '(minibuffer . nil))))))
     (funcall row "minibuffer none"
              (mp--try (lambda () (mp--describe (mp--frame '(minibuffer . none))))))
     (funcall row "minibuffer window"
              (mp--try (lambda ()
                         (let ((f1 (mp--frame)))
                           (let ((f (mp--frame (cons 'minibuffer (minibuffer-window f1)))))
                             (list (mp--describe f)
                                   (eq (window-frame (minibuffer-window f)) f1)))))))
     (funcall row "minibuffer dead window"
              (mp--try (lambda ()
                         (let* ((f1 (mp--frame)) (w (minibuffer-window f1)))
                           (delete-frame f1)
                           (mp--describe (mp--frame (cons 'minibuffer w)))))))
     (funcall row "minibuffer 42"
              (mp--try (lambda () (mp--describe (mp--frame '(minibuffer . 42))))))
     (funcall row "minibuffer only"
              (mp--try (lambda () (let ((f (mp--frame '(minibuffer . only))))
                                    (list (mp--describe f)
                                          (eq (frame-root-window f) (minibuffer-window f)))))))
     (funcall row "child with minibuffer nil"
              (mp--try (lambda ()
                         (let* ((p (mp--frame))
                                (c (mp--frame (cons 'parent-frame p) '(minibuffer . nil))))
                           (list (mp--describe c)
                                 (eq (window-frame (minibuffer-window c)) p))))))
     (funcall row "delete default-minibuffer-frame"
              (mp--try (lambda ()
                         (let* ((m (mp--frame '(minibuffer . only)))
                                (old default-minibuffer-frame))
                           (setq default-minibuffer-frame m)
                           (delete-frame m)
                           (list :was-only t
                                 :now (cond ((eq default-minibuffer-frame mp--initial) 'initial)
                                            ((framep default-minibuffer-frame)
                                             (if (frame-live-p default-minibuffer-frame) 'other-live 'dead))
                                            (t default-minibuffer-frame))
                                 :restore (progn (setq default-minibuffer-frame old) t))))))
     (funcall row "minibuffer nil without live default"
              (mp--try (lambda ()
                         (let ((old default-minibuffer-frame))
                           (setq default-minibuffer-frame nil)
                           (let* ((before (length (frame-list)))
                                  (f (mp--frame '(minibuffer . nil))))
                             (prog1 (list (mp--describe f)
                                          :new-frames (- (length (frame-list)) before)
                                          :default-is-minibuffer-only
                                          (and (framep default-minibuffer-frame)
                                               (eq (frame-root-window default-minibuffer-frame)
                                                   (minibuffer-window default-minibuffer-frame))))
                               (setq default-minibuffer-frame old)))))))
     (with-temp-buffer
       (dolist (r (nreverse rows)) (insert "MINIBUFFER-PARAM " (prin1-to-string r) "\n"))
       (let ((coding-system-for-write (quote utf-8-unix)))
         (write-region nil nil (getenv "NEOMACS_COMMIT_RESULT_FILE") (quote append) (quote silent))))
     (kill-emacs 0))))
