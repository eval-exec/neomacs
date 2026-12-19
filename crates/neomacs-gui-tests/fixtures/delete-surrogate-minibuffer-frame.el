;;; delete-surrogate-minibuffer-frame.el --- GH #1110 parity fixture -*- lexical-binding: t; -*-

;; GNU `delete_frame' (src/frame.c:2683-2699) refuses to delete a frame whose
;; minibuffer window another live frame uses, even with FORCE t.  It first
;; deletes the frame's own child frames (src/frame.c:2646-2672), so a child
;; still under the frame goes with it.

(setq inhibit-startup-screen t)

(defun dsm--try (thunk)
  (condition-case err (progn (funcall thunk) 'ok) (error (list 'error (cadr err)))))

(defun dsm--frame (&rest params)
  (make-frame (append '((visibility . nil) (width . 40) (height . 10)) params)))

(defun dsm--case (name reparent force)
  "Child of F1 using F1's minibuffer; REPARENT is `f2', nil or `keep'."
  (let* ((f1 (dsm--frame))
         (f2 (dsm--frame))
         (child (dsm--frame (cons 'parent-frame f1)
                            (cons 'minibuffer (minibuffer-window f1)))))
    (pcase reparent
      ('f2 (set-frame-parameter child 'parent-frame f2))
      ('nil (set-frame-parameter child 'parent-frame nil))
      ('keep nil))
    (let ((result (dsm--try (lambda () (delete-frame f1 force)))))
      (prog1
          (list name
                :delete result
                :live (list (frame-live-p f1) (frame-live-p f2) (frame-live-p child))
                :child-minibuffer-valid (and (frame-live-p child)
                                             (window-valid-p (minibuffer-window child)))
                :minibuffer-frame-list (dsm--try #'minibuffer-frame-list))
        (dolist (frame (list child f1 f2))
          (when (frame-live-p frame) (ignore-errors (delete-frame frame t))))))))

(run-at-time
 0.5 nil
 (lambda ()
   (condition-case err
       (let ((coding-system-for-write 'utf-8-unix)
             (rows (list (dsm--case "reparented to f2" 'f2 nil)
                         (dsm--case "reparented to f2, force t" 'f2 t)
                         (dsm--case "unparented" nil nil)
                         (dsm--case "still under f1" 'keep nil))))
         (with-temp-buffer
           (dolist (row rows)
             (insert (format "SURROGATE %S\n" row)))
           (write-region nil nil (getenv "NEOMACS_COMMIT_RESULT_FILE") 'append 'silent))
         (kill-emacs 0))
     (error
      (ignore-errors
        (write-region (format "SURROGATE FAIL %S\n" err) nil
                      (getenv "NEOMACS_COMMIT_RESULT_FILE") 'append 'silent))
      (kill-emacs 1)))))
