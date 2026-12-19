;;; tetris-xpm-color-symbols.el --- M-x tetris XPM :color-symbols (#895) -*- lexical-binding: t; -*-

;; Starts real `M-x tetris' (pausing the timer so the board stays static) and
;; exports the GUI frame.  `gamegrid-colorize-glyph' builds every board cell
;; from an XPM whose color table uses ONLY symbolic `s` keys (`+ s col1`,
;; `. s col2`, `- s col3`) resolved through `:color-symbols'.  Without
;; `:color-symbols', every cell falls back to the frame foreground color and
;; the entire 10x20 field renders as one monochrome block.
(setq inhibit-startup-screen t)
(menu-bar-mode -1)
(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(blink-cursor-mode -1)
(setq-default cursor-type nil)
;; Distinct white foreground on dark background makes the unpatched bug
;; unmistakable: every unresolved symbolic XPM cell paints #ffffff (one white
;; block) instead of #000000 (blank field), #4c4c4c/#666666/#7f7f7f (border),
;; and saturated piece colors.
(set-face-attribute 'default nil :foreground "#ffffff" :background "#111111"
                    :height 90)

(defun neo-tetris-finish ()
  (condition-case err
      (progn
        (redisplay t)
        (when (and (not (featurep 'neomacs))
                   (eq window-system 'x)
                   (fboundp 'x-export-frames))
          (let ((coding-system-for-write 'no-conversion))
            (with-temp-file (getenv "NEOMACS_DEBUG_SURFACE_READBACK_PNG")
              (set-buffer-multibyte nil)
              (insert (x-export-frames nil 'png)))))
        (kill-emacs 0))
    (error (princ (format "TETRIS-FAIL %S\n" err) 'external-debugging-output)
           (kill-emacs 1))))

;; Run `M-x tetris' after startup once the GUI frame is live, then pause and
;; capture the painted frame.
(run-at-time 0.3 nil
             (lambda ()
               (condition-case err
                   (progn
                     (tetris)
                     (tetris-pause-game)
                     (redisplay t)
                     (run-at-time 1.2 nil #'neo-tetris-finish))
                 (error (princ (format "TETRIS-START-FAIL %S\n" err)
                               'external-debugging-output)
                        (kill-emacs 1)))))
