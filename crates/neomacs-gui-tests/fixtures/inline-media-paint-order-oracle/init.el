;;; init.el --- Inline media vs adjacent text row paint-order oracle -*- lexical-binding: t; -*-

(require 'json)

(setq inhibit-startup-screen t)
(setq initial-scratch-message nil)
(setq ring-bell-function #'ignore)
(setq-default cursor-type nil)
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))
(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(when (fboundp 'menu-bar-mode) (menu-bar-mode -1))
(when (fboundp 'scroll-bar-mode) (scroll-bar-mode -1))
(when (fboundp 'fringe-mode) (fringe-mode 0))

(defconst paint-order-bg "#102030")
(defconst paint-order-fg "#ffffff")

(defun paint-order-probe ()
  (let* ((dir (getenv "NEOMACS_PAINT_ORDER_DIR"))
         (blue-ppm (expand-file-name "solid-blue-30x30.ppm" dir))
         (magenta-ppm (expand-file-name "solid-magenta-30x30.ppm" dir))
         (failed-img (create-image "/nonexistent/paint-order-missing.png" 'png))
         (blue-img (create-image blue-ppm 'pbm nil :scale 1))
         (magenta-img (create-image magenta-ppm 'pbm nil :scale 1))
         (buf (get-buffer-create "*inline-media-paint-order-oracle*")))
    (set-frame-parameter nil 'background-color paint-order-bg)
    (set-frame-parameter nil 'foreground-color paint-order-fg)
    (set-frame-font "DejaVu Serif-12:italic" nil t)
    (set-face-attribute 'default nil
                        :family "DejaVu Serif"
                        :height 120
                        :slant 'italic
                        :background paint-order-bg
                        :foreground paint-order-fg)
    (switch-to-buffer buf)
    (erase-buffer)
    (setq-local mode-line-format nil)
    (setq-local header-line-format nil)
    (setq-local cursor-type nil)
    (setq-local truncate-lines t)
    ;; Row 0: failed-image hollow box (30x30, red border, green interior)
    ;;        immediately followed by italic `X' (negative left bearing).
    ;; Row 1: real loaded 30x30 solid blue image immediately followed by italic `X'.
    ;; Row 2: preceding italic `f' (positive right overhang) immediately followed
    ;;        by real loaded 30x30 solid magenta image, then a space.
    (insert (propertize "A" 'display failed-img
                        'face '(:foreground "#ff0000" :background "#00ff00"))
            "X\n"
            (propertize "B" 'display blue-img)
            "X\n"
            "f"
            (propertize "C" 'display magenta-img)
            " \n")
    (goto-char (point-max))
    (let ((sz-failed (image-size failed-img t))
          (sz-blue (image-size blue-img t))
          (sz-magenta (image-size magenta-img t)))
      (redisplay t)
      (run-at-time
       0.5 nil
       (lambda ()
         (redisplay t)
         (let ((p-failed (posn-x-y (posn-at-point 1)))
               (p-x0 (posn-x-y (posn-at-point 2)))
               (p-blue (posn-x-y (posn-at-point 4)))
               (p-x1 (posn-x-y (posn-at-point 5)))
               (p-f (posn-x-y (posn-at-point 7)))
               (p-magenta (posn-x-y (posn-at-point 8))))
           (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
             (insert
              (json-encode
               (list
                (cons "native-engine"
                      (if (fboundp 'neomacs--write-frame-snapshot) t :json-false))
                (cons "graphic" (if (display-graphic-p) t :json-false))
                (cons "sz-failed" (list (car sz-failed) (cdr sz-failed)))
                (cons "sz-blue" (list (car sz-blue) (cdr sz-blue)))
                (cons "sz-magenta" (list (car sz-magenta) (cdr sz-magenta)))
                (cons "p-failed" (list (car p-failed) (cdr p-failed)))
                (cons "p-x0" (list (car p-x0) (cdr p-x0)))
                (cons "p-blue" (list (car p-blue) (cdr p-blue)))
                (cons "p-x1" (list (car p-x1) (cdr p-x1)))
                (cons "p-f" (list (car p-f) (cdr p-f)))
                (cons "p-magenta" (list (car p-magenta) (cdr p-magenta)))))))
           (when (getenv "NEOMACS_GNU_EXPORT_PNG")
             (let ((coding-system-for-write 'no-conversion))
               (with-temp-file (getenv "NEOMACS_GNU_EXPORT_PNG")
                 (set-buffer-multibyte nil)
                 (insert (x-export-frames nil 'png)))))))))
    (run-at-time 1.8 nil (lambda () (kill-emacs 0)))))

(condition-case err
    (paint-order-probe)
  (error
   (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
     (insert (prin1-to-string err)))
   (kill-emacs 1)))
