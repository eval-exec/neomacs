;;; -*- lexical-binding: t; -*-
;;; Attested GUI oracle for `tab-stop-list` display independence and
;;; `current-column` invalidation across `(redisplay t)`.
;;;
;;; GNU Emacs 31.1 (`a360712c9d272d950d8d8255ef74570f7e90b7d9`):
;;; - `src/xdisp.c:3411,33856-33886`: display `'\t'` expansion depends solely
;;;   on `it->tab_width = SANE_TAB_WIDTH (current_buffer)`.
;;; - `lisp/indent.el:680-690`: `tab-stop-list` is solely for `tab-to-tab-stop`
;;;   and `edit-tab-stops`, never read by C display.
;;; - `src/buffer.c:2351` + `src/xdisp.c`: active frame redisplay visits the
;;;   minibuffer/windows via `set_buffer_internal`, invalidating
;;;   `last_known_column_point` so `(current-column)` reflects `(setq-local tab-width 4)`.

(let ((out (or (getenv "NEOMACS_TSL_RESULT_FILE")
               (error "NEOMACS_TSL_RESULT_FILE not set"))))
  (condition-case err
      (let ((buf (get-buffer-create "*tsl-gui-oracle*")))
        (set-window-buffer (selected-window) buf)
        (delete-other-windows)
        (let ((result
               (with-current-buffer buf
                 (erase-buffer)
                 (insert "\tX\n")
                 (goto-char 2)
                 (redisplay t)
                 (let* ((probe (lambda ()
                                 (list :tw tab-width
                                       :tsl tab-stop-list
                                       :x (car (posn-x-y (posn-at-point)))
                                       :col (current-column)
                                       :pcol (car (posn-col-row (posn-at-point))))))
                        (r0 (funcall probe))
                        (_ (setq-local tab-stop-list '(30)))
                        (_ (redisplay t))
                        (r1 (funcall probe))
                        (_ (setq-local tab-width 4))
                        (_ (redisplay t))
                        (r2 (funcall probe))
                        (_ (setq-local tab-stop-list nil))
                        (_ (redisplay t))
                        (r3 (funcall probe))
                        (edit-stop
                         (with-temp-buffer
                           (setq-local indent-tabs-mode nil)
                           (setq-local tab-stop-list '(6 12))
                           (tab-to-tab-stop)
                           (current-column))))
                   (list :default r0
                         :tsl-30 r1
                         :tw-4-with-tsl r2
                         :tw-4-no-tsl r3
                         :tab-to-tab-stop edit-stop)))))
          (with-temp-file out
            (insert (format "TSL-GUI-PASS %S\n" result)))))
    (error
     (with-temp-file out
       (insert (format "TSL-GUI-ERROR %S\n" err)))))
  (kill-emacs 0))
