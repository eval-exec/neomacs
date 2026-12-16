;;; frame-font-parameter-oracle.el --- explicit frame font request oracle -*- lexical-binding: t; -*-
;;;
;;; GNU `gui_set_frame_parameters_1' (src/frame.c:5241-5245) saves an explicit
;;; user `font' frame parameter verbatim on `font-parameter'; the opened font
;;; object is the frame's realized font, not that request slot. Setting `:font'
;;; on the default face is not a user `font' frame parameter, so it leaves
;;; `font-parameter' nil while `:font' resolves to an opened font object.
(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)

(let ((out (getenv "NEOMACS_COMMIT_RESULT_FILE"))
      (lines nil))
  (condition-case err
      (progn
        (let ((explicit (make-frame '((name . "font-param-explicit")
                                      (font . "DejaVu Sans Mono-10")
                                      (width . 40)
                                      (height . 10)))))
          (push (format "FONT-PARAM %S %S %S"
                        (frame-parameter explicit 'font-parameter)
                        (type-of (frame-parameter explicit 'font-parameter))
                        (fontp (frame-parameter explicit 'font)))
                lines)
          (delete-frame explicit))
        (let ((face-font (make-frame '((name . "font-param-face")
                                       (width . 40)
                                       (height . 10)))))
          (set-face-attribute 'default face-font :font "DejaVu Sans Mono-12")
          (let ((default-font (face-attribute 'default :font face-font)))
            (push (format "DEFAULT-FACE %S %S %S"
                          (frame-parameter face-font 'font-parameter)
                          (type-of (frame-parameter face-font 'font-parameter))
                          (and default-font (fontp default-font)))
                  lines))
          (delete-frame face-font))
        (when (and out (not (string-empty-p out)))
          (with-temp-file out
            (dolist (line (nreverse lines))
              (insert line "\n"))
            (insert "FRAME-FONT-PASS\n"))))
    (error
     (when (and out (not (string-empty-p out)))
       (with-temp-file out
         (insert (format "ERROR %S\n" err)))))))
(kill-emacs 0)
