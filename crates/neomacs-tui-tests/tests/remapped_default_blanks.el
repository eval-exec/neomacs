;;; remapped_default_blanks.el --- blank cells of a remapped default face  -*- lexical-binding: t -*-

;; Each press of <f5> shows the next case and names it in the echo area.
;; <f6> shows the buffer of the daemon test.

(menu-bar-mode -1)
(setq ring-bell-function #'ignore
      inhibit-startup-screen t)

(defun remapped-blanks-buffer (name)
  "Show a buffer NAME of short lines."
  (delete-other-windows)
  (switch-to-buffer (get-buffer-create name))
  (erase-buffer)
  (setq-local mode-line-format " M "
              header-line-format nil
              truncate-lines t)
  (insert "one two three\ntwo\n" (make-string 200 ?x) "\n")
  (goto-char (point-min)))

(defun remapped-blanks-colored-buffer (name)
  "Show a buffer NAME of short lines with a default background of its own."
  (set-face-attribute 'default nil
                      :foreground "#eeffff" :background "#212121")
  (remapped-blanks-buffer name)
  (setq-local face-remapping-alist
              '((default (:background "#3e3e3e") default))))

(defvar remapped-blanks-cases
  (list
   ;; The first cases run while `default' has no color yet.
   (cons "inverse margins on a terminal without colors"
         (lambda ()
           (remapped-blanks-buffer "plain")
           (set-face-attribute 'margin nil :inverse-video t)
           (set-window-margins nil 4 3)))
   (cons "inverse margins beside a remapped face"
         (lambda ()
           (remapped-blanks-buffer "beside")
           (setq-local face-remapping-alist '((bold italic)))
           (set-window-margins nil 4 3)))
   (cons "inverse margins beside a remapped default"
         (lambda ()
           (remapped-blanks-colored-buffer "inverse")
           (set-window-margins nil 4 3)))
   (cons "margins in the color of the frame"
         (lambda ()
           (remapped-blanks-colored-buffer "frame color")
           (set-face-attribute 'margin nil
                               :inverse-video 'unspecified
                               :background "#212121")
           (set-window-margins nil 4 3)))
   (cons "margins in a face of their own"
         (lambda ()
           (remapped-blanks-colored-buffer "margins")
           (set-face-attribute 'margin nil
                               :inverse-video 'unspecified
                               :background "#005f00")
           (set-window-margins nil 4 3)))
   (cons "the left mark of a scrolled line"
         (lambda ()
           (remapped-blanks-colored-buffer "scrolled")
           (set-window-hscroll nil 5)))))

(defun remapped-blanks-next ()
  "Show the next case."
  (interactive)
  (let ((case (pop remapped-blanks-cases)))
    (funcall (cdr case))
    (message "case: %s" (car case))))

(defun remapped-blanks-reused ()
  "Show a buffer that redisplay can reuse while the minibuffer is read."
  (interactive)
  (remapped-blanks-colored-buffer "reused")
  (setq-default cursor-in-non-selected-windows nil)
  (message "case: reused"))

(global-set-key (kbd "<f6>") #'remapped-blanks-reused)
(global-set-key (kbd "<f5>") #'remapped-blanks-next)

;;; remapped_default_blanks.el ends here
