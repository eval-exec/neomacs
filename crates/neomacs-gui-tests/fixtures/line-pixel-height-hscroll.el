;;; line-pixel-height-hscroll.el --- Hidden-prefix row metrics -*- lexical-binding: t; -*-
(require 'json)
(setq inhibit-startup-screen t auto-hscroll-mode nil create-lockfiles nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)

(defun lph-hscroll-ready-rows (numbers)
  "Return requested current matrix rows, or fail within 32 redisplays/two seconds.
Only missing geometry is a readiness retry; a wrong non-nil height is recorded."
  (let* ((deadline (+ (float-time) 2.0))
         (attempts 0)
         (origin (list (current-buffer) (point) (window-start) (window-hscroll)))
         (geometry (mapcar #'window-line-height numbers)))
    (while (memq nil geometry)
      (when (or (>= attempts 32) (>= (float-time) deadline))
        (error "Matrix readiness expired: rows=%S attempts=%S geometry=%S origin=%S actual=%S"
               numbers attempts geometry origin
               (list (current-buffer) (point) (window-start) (window-hscroll))))
      (redisplay t)
      (setq attempts (1+ attempts)
            geometry (mapcar #'window-line-height numbers))
      (unless (equal origin (list (current-buffer) (point) (window-start) (window-hscroll)))
        (error "Matrix readiness changed query origin: before=%S after=%S"
               origin (list (current-buffer) (point) (window-start) (window-hscroll)))))
    geometry))

(defun lph-hscroll-sample (tall-prefix &optional content-height kind)
  (remove-overlays)
  (erase-buffer)
  (setq-local truncate-lines t)
  (setq-local line-spacing nil)
  (insert (make-string 300 ?x) "\n")
  (when tall-prefix
    (put-text-property 5 6 'face '(:height 2.0)))
  (pcase kind
    ('before-string
     (overlay-put (make-overlay 5 6) 'before-string "p"))
    ('overlay-only
     (overlay-put (make-overlay 5 6) 'before-string
                  (propertize "p" 'face '(:height 2.0))))
    ('replacement
     (put-text-property 5 6 'display
                        (propertize "Y" 'face '(:height 2.0))))
    ('replacement-boundary
     (put-text-property 5 6 'display
                        (concat (propertize "Y" 'face '(:height 2.0))
                                (make-string 299 ?x)))))
  (when content-height
    (put-text-property 301 302 'line-height t))
  (goto-char 10)
  (set-window-start nil 1 t)
  (set-window-hscroll nil 0)
  (redisplay t)
  (let ((visible (line-pixel-height)))
    (goto-char 200)
    (set-window-hscroll nil 180)
    (let ((direct (line-pixel-height)))
      (redisplay t)
      (let ((redisplayed (line-pixel-height)))
        `((visible . ,visible)
          (direct . ,direct)
          (redisplayed . ,redisplayed)
          (row-height . ,(caar (lph-hscroll-ready-rows '(0))))
          (hscroll . ,(window-hscroll)))))))

(defun lph-hscroll-following-row (tall-first)
  (remove-overlays)
  (erase-buffer)
  (setq-local truncate-lines t)
  (insert (make-string 300 ?x) "\n" (make-string 300 ?x) "\n")
  (when tall-first
    (put-text-property 235 302 'face '(:height 2.0)))
  (goto-char 400)
  (set-window-start nil 1 t)
  (set-window-hscroll nil 180)
  (redisplay t)
  (let* ((query (line-pixel-height))
         (rows (lph-hscroll-ready-rows '(0 1))))
    `((first . ,(caar rows))
      (second . ,(caadr rows))
      (query . ,query))))

(defun lph-hscroll-wrapped-short (include-newline)
  (remove-overlays)
  (erase-buffer)
  (setq-local truncate-lines nil)
  (setq-local line-spacing nil)
  (insert (make-string 140 ?x) "\n")
  (put-text-property 1 (if include-newline 142 141) 'face '(:height 0.7))
  (goto-char 1)
  (set-window-start nil 1 t)
  (set-window-hscroll nil 0)
  (redisplay t)
  (let ((rows (lph-hscroll-ready-rows '(0 1))))
    `((first . ,(caar rows))
      (second . ,(caadr rows)))))

(defun lph-row-probe (setup)
  "Apply SETUP, then measure the line GNU `line-pixel-height' and
`window-text-pixel-size' see.

`line-pixel-height' (`src/xdisp.c:Fline_pixel_height') walks the whole
screen line from its start (`move_it_by_lines` 0, then `line_bottom_y`).
`window-text-pixel-size' (`src/xdisp.c:window_text_pixel_size') stops at
TO, so a TO before the newline omits that glyph. A newline uses its own
font unless its `line-height' property is t (`src/xdisp.c:33754'). An
integer `line-height' is a pixel value (`calc_line_height_property`).
Buffer `line-spacing' is added by the iterator (`src/xdisp.c:3336')."
  (erase-buffer)
  (remove-overlays)
  (setq-local truncate-lines t
              line-spacing nil
              selective-display nil
              auto-hscroll-mode t)
  (set-window-hscroll nil 0)
  (funcall setup)
  (goto-char (point-min))
  (redisplay t)
  (let* ((nl (save-excursion
               (goto-char (point-min))
               (when (search-forward "\n" nil t)
                 (point))))
         (text-end (if nl (1- nl) (point-max)))
         (line-end (or nl (point-max)))
         (text-size (window-text-pixel-size nil (point-min) text-end))
         (line-size (window-text-pixel-size nil (point-min) line-end)))
    `((lph . ,(line-pixel-height))
      (text-w . ,(car text-size))
      (text-h . ,(cdr text-size))
      (line-w . ,(car line-size))
      (line-h . ,(cdr line-size))
      (nl . ,nl)
      (text-end . ,text-end)
      (line-end . ,line-end))))

(defun lph-produced-rows ()
  "Rows whose height comes from the glyphs the line produced.
A face shorter than the default, the same line with and without a
newline, a mixed taller face, an empty line, non-nil `line-spacing',
and a `line-height' text property."
  `((char-height . ,(frame-char-height))
    (default . ,(lph-row-probe (lambda () (insert "A\n"))))
    (short-plain . ,(lph-row-probe
                     (lambda ()
                       (insert (propertize "Abc" 'face '(:height 0.7))))))
    (short-two-faces . ,(lph-row-probe
                         (lambda ()
                           (insert (propertize "A" 'face '(:height 0.7))
                                   (propertize "B" 'face '(:height 0.7 :foreground "red"))))))
    (short-nl . ,(lph-row-probe
                  (lambda ()
                    (insert (propertize "Abc" 'face '(:height 0.7)) "\n"))))
    (mixed . ,(lph-row-probe
               (lambda ()
                 (insert "A" (propertize "B" 'face '(:height 2.0)) "\n"))))
    (empty . ,(lph-row-probe (lambda () (insert "\n"))))
    (spaced . ,(lph-row-probe
                (lambda ()
                  (setq-local line-spacing 4)
                  (insert "A\n"))))
    (line-height-px . ,(lph-row-probe
                        (lambda ()
                          (insert "A\n")
                          (put-text-property 2 3 'line-height 40))))
    (line-height-t . ,(lph-row-probe
                       (lambda ()
                         (insert (propertize "Abc" 'face '(:height 0.7)) "\n")
                         (put-text-property 4 5 'line-height t))))
    ;; GNU `handle_stop` (`src/xdisp.c:4200`) saves the preceding face for a
    ;; selective-display ellipsis, and `gui_produce_glyphs` (`src/xdisp.c:34356`)
    ;; still maxes those dots. The dots are the default face's ASCII font.
    ;; U+03B1..U+03B2 come from a shorter fontset font inside that same face,
    ;; so a `:height` spec on the Greek text would shrink the dots too.
    (sd2-body . ,(lph-with-short-greek-fontset
                  (lambda () (insert "αβ"))))
    (sd2 . ,(lph-with-short-greek-fontset
             (lambda ()
               (setq-local selective-display t)
               (insert "αβ\rhidden\nαβ"))))
    ;; The hscroll `$` is the buffer default face (`produce_special_glyphs`),
    ;; not the preceding fallback character.
    (hscroll-marker . ,(lph-with-short-greek-fontset
                        (lambda ()
                          (setq-local auto-hscroll-mode nil)
                          (insert (make-string 40 ?α) "\n")
                          (set-window-hscroll nil 2))))))

(defun lph-with-short-greek-fontset (setup)
  "Measure SETUP with the frame font at 10pt and a shorter Greek fontset font.
The Greek font is the realized default face's own family at :size 6.0, so
the fontset font is shorter than the default face's ASCII font on every
font set. A fixed external family (Hack) made this premise depend on the
installed font's line metrics: on the CI font set Hack is 22 px while
Noto Sans Mono CJK SC 10 pt is 17, so the selective-display dots could not
raise the row (GNU failed the sd2 assertion of the oracle)."
  (let ((saved (frame-parameter nil 'font)))
    (set-frame-font (font-spec :family "Noto Sans Mono CJK SC" :size 10.0) nil t)
    (let* ((face-font (face-attribute 'default :font))
           (family (and (fontp face-font) (font-get face-font :family)))
           (greek (if family
                      (font-spec :family family :size 6.0)
                    (font-spec :size 6.0))))
      (set-fontset-font t '(#x3b1 . #x3b2) greek))
    (unwind-protect
        (lph-row-probe setup)
      (set-fontset-font t '(#x3b1 . #x3b2) nil)
      (when saved
        (set-frame-font saved nil t)))))

(defun lph-hscroll-case (name)
  (pcase name
    ("tall" (lph-hscroll-sample t))
    ("tall-content" (lph-hscroll-sample t t))
    ("tall-before-string" (lph-hscroll-sample t nil 'before-string))
    ("tall-overlay" (lph-hscroll-sample nil nil 'overlay-only))
    ("tall-replacement" (lph-hscroll-sample nil nil 'replacement))
    ("tall-replacement-boundary"
     (lph-hscroll-sample nil nil 'replacement-boundary))
    (_ (error "Unknown hscroll metric case: %s" name))))

(defun lph-line-spacing-scroll-margin-case (margin target-offset)
  "Move to an exact-fit tall row inside pixel `scroll-margin' and observe `window-start'."
  (delete-other-windows)
  (let* ((top (selected-window))
         (_bot (split-window-below 20))
         (buf (get-buffer-create "*lph-margin*")))
    (select-window top)
    (switch-to-buffer buf)
    (erase-buffer)
    (dotimes (i 200)
      (insert (format "line %d\n" i)))
    ;; Remove mode-line on the 20-line top split so `window-body-height' is
    ;; an exact even multiple of `(frame-char-height)' (20 * ch = 10 exact-fit
    ;; double-height rows) synchronously on both GNU and Neomacs.
    (setq-local mode-line-format nil)
    (setq-local truncate-lines t)
    (let* ((ch (frame-char-height)))
      (setq-local line-spacing ch)
      (setq-local scroll-margin margin)
      (goto-char (point-min))
      (redisplay)
      (let* ((body-h (window-body-height nil t))
             (target-line (- (/ body-h (* 2 ch)) target-offset)))
        (forward-line target-line)
        (redisplay)
        (prog1
            `((char-height . ,ch)
              (body-height . ,body-h)
              (target-line . ,target-line)
              (window-start . ,(window-start))
              (point . ,(point)))
          (delete-other-windows))))))

(defun lph-line-spacing-scroll-margin ()
  "Review #21860/#21906 repro: tall exact-fit last & interior rows with `line-spacing' and `scroll-margin'."
  `((exact-last . ,(lph-line-spacing-scroll-margin-case 2 1))
    (interior-tall-margin2 . ,(lph-line-spacing-scroll-margin-case 2 2))
    (interior-tall . ,(lph-line-spacing-scroll-margin-case 3 2))
    (margin-zero-last . ,(lph-line-spacing-scroll-margin-case 0 1))))

(condition-case err
    (progn
      (unless (display-graphic-p) (error "Expected a graphical frame"))
      (switch-to-buffer (get-buffer-create "*line-height-hscroll*"))
      (delete-other-windows)
      (let* ((selected (getenv "NEOMACS_HSCROLL_CASE"))
             (cases (if selected (list selected)
                      '("tall" "tall-content" "tall-before-string" "tall-overlay"
                        "tall-replacement" "tall-replacement-boundary"
                        "following-row")))
             (state (if (equal selected "produced-row")
                        nil
                      `((plain . ,(lph-hscroll-sample nil))))))
        (dolist (name cases)
          (cond
           ((equal name "following-row")
            (setq state (append state
                                `((plain-first . ,(lph-hscroll-following-row nil))
                                  (tall-first . ,(lph-hscroll-following-row t))))))
           ((equal name "wrapped-short")
            (setq state (append state
                                `((all-short . ,(lph-hscroll-wrapped-short t))
                                  (default-newline . ,(lph-hscroll-wrapped-short nil))))))
           ((equal name "line-spacing-scroll-margin")
            (setq state (append state
                                `((line-spacing-scroll-margin . ,(lph-line-spacing-scroll-margin))))))
           ((equal name "produced-row")
            (setq state (append state
                                `((produced-row . ,(lph-produced-rows))))))
           (t
            (setq state (append state
                                (list (cons (intern name) (lph-hscroll-case name))))))))
        (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
          (insert (json-encode state))))
      (when (fboundp 'neomacs--write-frame-snapshot)
        (neomacs--write-frame-snapshot
         (concat (getenv "NEOMACS_GUI_STATE_JSON") ".frame.json") nil 'json))
      (kill-emacs 0))
  (error
   (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
     (insert (json-encode `((error . ,(prin1-to-string err))))))
   (kill-emacs 1)))
