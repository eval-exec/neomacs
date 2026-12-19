;;; font-backend-parameter.el --- X11 `font-backend' parity fixture -*- lexical-binding: t; -*-

;; `gui_set_font_backend' (src/frame.c:5742-5795) runs `font_update_drivers'
;; (src/font.c:3622-3729) over the frame's driver list: it turns the
;; requested drivers on, moves them to the front in request order, and stores
;; the drivers that are on.  `font-family-list' walks that list, on and off
;; drivers alike, so its order follows the parameter.

(setq inhibit-startup-screen t)

(defvar font-backend-parameter--records nil
  "Records, newest first.  A list keeps the fixture independent of the
current buffer's point, which `make-frame' must not move.")

(defun font-backend-parameter--record (label value)
  (push (format "FONT-BACKEND %s %S\n" label value) font-backend-parameter--records))

(defun font-backend-parameter--set (frame value)
  (condition-case err
      (progn
        (modify-frame-parameters frame (list (cons 'font-backend value)))
        (frame-parameter frame 'font-backend))
    (error (list 'error err))))

(defun font-backend-parameter--families (frame)
  (let ((families (font-family-list frame)))
    (list (length families) (car families) (car (last families))
          (sha1 (prin1-to-string families)))))

(run-at-time
 0.5 nil
 (lambda ()
   (condition-case err
       (let ((coding-system-for-write 'utf-8-unix)
             (frame (selected-frame)))
         (with-temp-buffer
           (font-backend-parameter--record
            "initial" (frame-parameter frame 'font-backend))
           (font-backend-parameter--record
            "alist" (assq 'font-backend (frame-parameters frame)))
           (font-backend-parameter--record
            "families" (font-backend-parameter--families frame))
           (dolist (value (list '(x) "ftcr, x" "\v x,,\f\tftcr ," '(no-such-driver)
                                nil '(ftcrhb x) 42
                                ;; `Fmemq' over a dotted list signals at the
                                ;; first driver missing before the tail.
                                '(ftcrhb . t)
                                ;; Drivers match by `eq': an uninterned x is
                                ;; no driver.
                                (list (make-symbol "x"))))
             (font-backend-parameter--record
              (format "set %S" value) (font-backend-parameter--set frame value))
             (font-backend-parameter--record
              "families" (font-backend-parameter--families frame)))
           ;; A creation parameter that signals leaves no frame behind
           ;; (`do_unwind_create_frame').
           (let ((before (length (frame-list))))
             (font-backend-parameter--record
              "bad-creation"
              (list (condition-case err
                        (make-frame '((visibility . nil) (font-backend . 42)))
                      (error err))
                    (- (length (frame-list)) before))))
           (let ((plain (make-frame '((visibility . nil))))
                 (x-only (make-frame '((visibility . nil) (font-backend x)))))
             (font-backend-parameter--record
              "new-frame" (frame-parameter plain 'font-backend))
             (font-backend-parameter--record
              "new-frame (x)" (frame-parameter x-only 'font-backend))
             (font-backend-parameter--record
              "new-frame (x) families" (font-backend-parameter--families x-only)))
           (apply #'insert (reverse font-backend-parameter--records))
           (write-region nil nil (getenv "NEOMACS_COMMIT_RESULT_FILE") 'append 'silent))
         (kill-emacs 0))
     (error
      (ignore-errors
        (write-region (format "FONT-BACKEND FAIL %S\n" err) nil
                      (getenv "NEOMACS_COMMIT_RESULT_FILE") 'append 'silent))
      (kill-emacs 1)))))
