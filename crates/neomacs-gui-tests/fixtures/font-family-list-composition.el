;;; font-family-list-composition.el --- X11 `font-family-list' parity fixture -*- lexical-binding: t; -*-

;; GNU concatenates every frame font driver's `list_family' without removing
;; duplicates (src/font.c:4442-4462): on an X frame, Fontconfig's per-font
;; names, the X server's core-font families, and Fontconfig's again.

(setq inhibit-startup-screen t)

(run-at-time
 0.5 nil
 (lambda ()
   (condition-case err
       (let ((coding-system-for-write 'utf-8-unix)
             (families (font-family-list)))
         (with-temp-buffer
           (insert (format "FAMILY-LIST count %d\n" (length families)))
           ;; Each name is its interned family symbol's `symbol-name'
           ;; (src/font.c:4460): the same object every call, left in the
           ;; obarray, and multibyte only by `make_string''s rule or an
           ;; existing symbol's name.
           (insert (format "FAMILY-LIST identity %S %S\n"
                           (eq (car families) (car (font-family-list)))
                           (and (intern-soft (car families)) t)))
           (dolist (family families)
             (insert (format "FAMILY-LIST %S %S\n" family (multibyte-string-p family))))
           (write-region nil nil (getenv "NEOMACS_COMMIT_RESULT_FILE") 'append 'silent))
         (kill-emacs 0))
     (error
      (ignore-errors
        (write-region (format "FAMILY-LIST FAIL %S\n" err) nil
                      (getenv "NEOMACS_COMMIT_RESULT_FILE") 'append 'silent))
      (kill-emacs 1)))))
