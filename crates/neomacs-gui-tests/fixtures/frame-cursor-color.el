;;; frame-cursor-color.el --- frame cursor-color set while idle -*- lexical-binding: t; -*-

;; Starts with a blue (`#0000ff`) box cursor, settles into an idle frame,
;; changes only the `cursor-color` frame parameter to red (`#ff0000`) with
;; no buffer edits or point motion, redisplays, records the Lisp state, and
;; exports the painted frame.
;;
;; GNU contract: `x_set_cursor_color` (`src/xfns.c:1482-1546`) updates the
;; cursor GC / painted cursor and calls `update_face_from_frame_parameter`
;; (`src/xfaces.c:3920-3946`), which updates `cursor` face `:background` and
;; sets `f->face_change = true; fset_redisplay (f)`.  Under idle-skip, a
;; parameter-only change must still repaint the cursor in `#ff0000`.
(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(blink-cursor-mode -1)
(set-face-attribute 'default nil :height 300 :foreground "#000000" :background "#ffffff")
(set-frame-parameter nil 'cursor-color "#0000ff")
(switch-to-buffer (get-buffer-create "*frame-cursor-color*"))
(setq-local mode-line-format nil)
(insert "MMMM    MMMM\n")
(goto-char 7)

(defun neo-fcc-export ()
  (when-let* ((report (getenv "NEOMACS_FCC_REPORT")))
    (with-temp-file report
      (insert (format "%S\n"
                      (list (frame-parameter nil 'cursor-color)
                            (face-background 'cursor nil t))))))
  (when (and (not (featurep 'neomacs))
             (eq window-system 'x)
             (fboundp 'x-export-frames))
    (let ((coding-system-for-write 'no-conversion))
      (with-temp-file (getenv "NEOMACS_DEBUG_SURFACE_READBACK_PNG")
        (set-buffer-multibyte nil)
        (insert (x-export-frames nil 'png))))))

(run-at-time 1.0 nil
             (lambda ()
               ;; Establish an idle signature, then change only `cursor-color`.
               (redisplay t)
               (redisplay t)
               (modify-frame-parameters nil '((cursor-color . "#ff0000")))
               (redisplay t)))

(run-at-time 2.0 nil
             (lambda ()
               (condition-case err
                   (progn (redisplay t) (neo-fcc-export) (kill-emacs 0))
                 (error (princ (format "FCC-FAIL %S\n" err) 'external-debugging-output)
                        (kill-emacs 1)))))
