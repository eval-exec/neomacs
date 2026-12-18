;;; font-parameter-origin.el --- `font-parameter' GUI parity fixture -*- lexical-binding: t; -*-

;; GNU keeps the opened font in `FRAME_FONT' and the `font' parameter, and
;; records only the user's own `(font . VALUE)' request in `font-parameter'
;; (src/frame.c:5241-5245).  The default face taking over the font clears it
;; (`set_font_frame_param', src/xfaces.c:3975-3980).

(setq inhibit-startup-screen t)

(defun neo-font-parameter-record (key frame)
  (let ((entry (assq 'font-parameter (frame-parameters frame)))
        (coding-system-for-write 'utf-8-unix))
    (write-region
     (format "FONT-PARAMETER %s %S %S\n" key
             (cond ((null entry) 'absent)
                   ((fontp (cdr entry) 'font-object) 'font-object)
                   (t (cdr entry)))
             (fontp (frame-parameter frame 'font)))
     nil (getenv "NEOMACS_COMMIT_RESULT_FILE") 'append 'silent)))

(run-at-time
 0.5 nil
 (lambda ()
   (condition-case err
       (let ((f (selected-frame)))
         (neo-font-parameter-record 'initial f)
         (neo-font-parameter-record
          'plain-frame (make-frame '((visibility . nil))))
         (neo-font-parameter-record
          'frame-with-font
          (make-frame '((font . "DejaVu Sans Mono-9") (visibility . nil))))
         (modify-frame-parameters f '((font . "DejaVu Sans Mono-16")))
         (neo-font-parameter-record 'after-modify f)
         (set-face-attribute 'default f :family "DejaVu Serif")
         (neo-font-parameter-record 'after-face-family f)
         (modify-frame-parameters f '((font . "DejaVu Sans Mono-14")))
         (set-face-attribute 'default f :font "DejaVu Serif-13")
         (neo-font-parameter-record 'after-face-font f)
         (modify-frame-parameters f '((font . "DejaVu Sans Mono-14")))
         (set-face-attribute 'default nil :height 150)
         (neo-font-parameter-record 'after-global-height f)
         (kill-emacs 0))
     (error
      (ignore-errors
        (write-region (format "FONT-PARAMETER FAIL %S\n" err) nil
                      (getenv "NEOMACS_COMMIT_RESULT_FILE") 'append 'silent))
      (kill-emacs 1)))))
