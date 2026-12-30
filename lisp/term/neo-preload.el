;;; neo-preload.el --- dump-safe Neomacs backend defaults  -*- lexical-binding: t -*-

;; Copyright (C) 2026 Free Software Foundation, Inc.

;; This file is part of GNU Emacs.

;;; Commentary:

;; Keep backend defaults that must also exist in batch and TTY sessions here.
;; The full `term/neo-win' layer remains a GUI-runtime concern and is therefore
;; intentionally not loaded into the portable dump.

;;; Code:

;; GNU's X-capable build preloads this binding from term/x-win.el.  Neomacs
;; recognizes the same power-management keysym, so its dumped global map must
;; expose the same command even before the GUI terminal layer is loaded.
;; GNU's macOS and Windows builds do not load term/x-win.el.
(unless (memq system-type '(darwin windows-nt))
  (global-set-key [XF86WakeUp] #'ignore))

(defvar isearch-mode-map)
(defvar minibuffer-local-isearch-map)
(defvar ns-input-file)
(defvar ns-pop-up-frames)
(defvar command-line-default-directory)
(declare-function print-buffer "lpr" ())
(declare-function ns-hide-emacs "nsfns.m" (on))
(declare-function ns-hide-others "nsfns.m" ())
(declare-function ns-read-file-name "nsfns.m"
                  (prompt &optional dir mustmatch init dir-only-p))
(declare-function ns-show-character-palette "nsfns.m" ())
(declare-function ns-find-file "term/neo-preload" ())
(declare-function gui-set-selection "select" (type data))
(declare-function gui-get-selection "select" (&optional type data-type))

(defvar neomacs--darwin-super-bindings-installed nil
  "Non-nil once `neomacs--install-darwin-super-bindings' has run.
Prevents reloading `term/neo-preload' from `term/neo-win' after user
`init.el' from overwriting user rebindings of Cmd (`super') keys.")

(defun neomacs--install-darwin-isearch-super-bindings ()
  "Install macOS Nextstep-like `super' bindings in isearch keymaps.
Mirrors GNU 31.1 `lisp/term/ns-win.el:122-129'."
  (define-key minibuffer-local-isearch-map [?\s-f]
    'isearch-forward-exit-minibuffer)
  (define-key isearch-mode-map [?\s-f] 'isearch-repeat-forward)
  (define-key minibuffer-local-isearch-map [?\s-F]
    'isearch-reverse-exit-minibuffer)
  (define-key isearch-mode-map [?\s-F] 'isearch-repeat-backward))

(defun neomacs--install-darwin-super-bindings ()
  "Install macOS Nextstep-like Cmd (`super') keybindings.
Ported from GNU Emacs 31.1 `lisp/term/ns-win.el:100-158'.  Called only
when `system-type' is `darwin' so Linux and Windows keymaps stay
identical to GNU GTK/X11.

NS-only commands from GNU `ns-win.el' are all ported on `darwin':
- `ns-prev-frame' (`s-~'): pure Elisp `(other-frame -1)', defined here.
- `ns-print-buffer' (`s-p'): ported verbatim from GNU `ns-win.el:625-640'.
- `ns-do-hide-emacs' (`s-h'): calls `ns-hide-emacs'.
- `ns-do-hide-others' (`s-H', `M-s-h'): calls `ns-hide-others'.
- `ns-open-file-using-panel' (`s-o'), `ns-write-file-using-panel' (`s-S'),
  `ns-find-file': ported from GNU `ns-win.el:469-523' over `ns-read-file-name'.
- `ns-popup-color-panel' (`s-C'): native AppKit `NSColorPanel' subr.
- `ns-do-show-character-palette' (`C-s-SPC'): ported from GNU
  `ns-win.el:588-590' over `ns-show-character-palette'.
- `ns-copy-including-secondary' (`s-c') and `ns-paste-secondary' (`s-y'):
  ported verbatim from GNU `ns-win.el:707-715'."
  (unless (boundp 'ns-input-file)
    (set 'ns-input-file nil))
  (unless (boundp 'ns-pop-up-frames)
    (set 'ns-pop-up-frames 'fresh))
  (unless (fboundp 'ns-prev-frame)
    (fset 'ns-prev-frame
          (lambda ()
            "Switch to previous visible frame."
            (interactive)
            (other-frame -1))))
  ;; Ask user for confirm before printing.  Due to Kevin Rodgers.
  ;; Ported verbatim from GNU Emacs 31.1 `lisp/term/ns-win.el:625-640'.
  (unless (fboundp 'ns-print-buffer)
    (defalias 'ns-print-buffer
      (lambda ()
        "Interactive front-end to `print-buffer': asks for user confirmation first."
        (interactive)
        (if (and (called-interactively-p 'interactive)
                 (or (listp last-nonmenu-event)
                     (and (char-or-string-p (event-basic-type last-command-event))
                          (memq 'super (event-modifiers last-command-event)))))
            (let ((last-nonmenu-event (if (listp last-nonmenu-event)
                                          last-nonmenu-event
                                        ;; Fake it:
                                        '(mouse-1 POSITION 1))))
              (if (y-or-n-p (format "Print buffer %s? " (buffer-name)))
                  (print-buffer)
                (error "Canceled")))
          (print-buffer)))))
  ;; Ported from GNU Emacs 31.1 `lisp/term/ns-win.el:570-578'.
  (unless (fboundp 'ns-do-hide-emacs)
    (defalias 'ns-do-hide-emacs
      (lambda ()
        (interactive)
        (ns-hide-emacs t))))
  (unless (fboundp 'ns-do-hide-others)
    (defalias 'ns-do-hide-others
      (lambda ()
        (interactive)
        (ns-hide-others))))
  ;; Ported from GNU Emacs 31.1 `lisp/term/ns-win.el:469-523'.
  (unless (fboundp 'ns-find-file)
    (defalias 'ns-find-file
      (lambda ()
        "Do a `find-file' with the `ns-input-file' as argument."
        (interactive)
        (let* ((f (file-truename
                   (expand-file-name (pop ns-input-file)
                                     command-line-default-directory)))
               (file (find-file-noselect f))
               (bufwin1 (get-buffer-window file 'visible))
               (bufwin2 (get-buffer-window "*scratch*" 'visible)))
          (cond
           (bufwin1
            (select-frame (window-frame bufwin1))
            (raise-frame (window-frame bufwin1))
            (select-window bufwin1))
           ((and (eq ns-pop-up-frames 'fresh) bufwin2)
            (when (fboundp 'ns-hide-emacs) (ns-hide-emacs 'activate))
            (select-frame (window-frame bufwin2))
            (raise-frame (window-frame bufwin2))
            (select-window bufwin2)
            (find-file f))
           (ns-pop-up-frames
            (when (fboundp 'ns-hide-emacs) (ns-hide-emacs 'activate))
            (let ((pop-up-frames t)) (pop-to-buffer file nil)))
           (t
            (when (fboundp 'ns-hide-emacs) (ns-hide-emacs 'activate))
            (find-file f)))))))
  (unless (fboundp 'ns-open-file-using-panel)
    (defalias 'ns-open-file-using-panel
      (lambda ()
        "Pop up open-file panel, and load the result in a buffer."
        (interactive)
        ;; Prompt dir defaultName isLoad initial.
        (setq ns-input-file (ns-read-file-name "Select File to Load" nil t nil))
        (if ns-input-file
            (and (setq ns-input-file (list ns-input-file)) (ns-find-file))))))
  (unless (fboundp 'ns-write-file-using-panel)
    (defalias 'ns-write-file-using-panel
      (lambda ()
        "Pop up save-file panel, and save buffer in resulting name."
        (interactive)
        (let (ns-output-file)
          ;; Prompt dir defaultName isLoad initial.
          (setq ns-output-file (ns-read-file-name "Save As" nil nil nil))
          (if ns-output-file
              (progn
                (message "%s" ns-output-file)
                (write-file ns-output-file))
            (message nil))))))
  ;; Ported from GNU Emacs 31.1 `lisp/term/ns-win.el:588-590'.
  (unless (fboundp 'ns-do-show-character-palette)
    (defalias 'ns-do-show-character-palette
      (lambda ()
        (interactive)
        (ns-show-character-palette))))
  ;; Ported verbatim from GNU Emacs 31.1 `lisp/term/ns-win.el:707-715'.
  (unless (fboundp 'ns-copy-including-secondary)
    (defalias 'ns-copy-including-secondary
      (lambda ()
        (interactive)
        (call-interactively 'kill-ring-save)
        (gui-set-selection 'SECONDARY (buffer-substring (point) (mark t))))))
  (unless (fboundp 'ns-paste-secondary)
    (defalias 'ns-paste-secondary
      (lambda ()
        (interactive)
        (insert (gui-get-selection 'SECONDARY)))))
  ;; Nextstep-like bindings for command key sequences (ns-win.el:101-158).
  (define-key global-map [?\s-,] 'customize)
  (define-key global-map [?\s-'] 'next-window-any-frame)
  (define-key global-map [?\s-`] 'other-frame)
  (define-key global-map [?\s-~] 'ns-prev-frame)
  (define-key global-map [?\s--] 'center-line)
  (define-key global-map [?\s-:] 'ispell)
  (define-key global-map [?\s-?] 'info)
  (define-key global-map [?\s-^] 'kill-some-buffers)
  (define-key global-map [?\s-&] 'kill-current-buffer)
  (define-key global-map [?\s-C] 'ns-popup-color-panel)
  (define-key global-map [?\s-D] 'dired)
  (define-key global-map [?\s-E] 'edit-abbrevs)
  (define-key global-map [?\s-L] 'shell-command)
  (define-key global-map [?\s-M] 'manual-entry)
  (define-key global-map [?\s-S] 'ns-write-file-using-panel)
  (define-key global-map [?\s-a] 'mark-whole-buffer)
  (define-key global-map [?\s-c] 'ns-copy-including-secondary)
  (define-key global-map [?\s-d] 'isearch-repeat-backward)
  (define-key global-map [?\s-e] 'isearch-yank-kill)
  (define-key global-map [?\s-f] 'isearch-forward)
  (define-key esc-map [?\s-f] 'isearch-forward-regexp)
  (define-key global-map [?\s-F] 'isearch-backward)
  (define-key esc-map [?\s-F] 'isearch-backward-regexp)
  (define-key global-map [?\s-g] 'isearch-repeat-forward)
  (define-key global-map [?\s-h] 'ns-do-hide-emacs)
  (define-key global-map [?\s-H] 'ns-do-hide-others)
  (define-key global-map [?\M-\s-h] 'ns-do-hide-others)
  (define-key global-map [?\s-j] 'exchange-point-and-mark)
  (define-key global-map [?\s-k] 'kill-current-buffer)
  (define-key global-map [?\s-l] 'goto-line)
  (define-key global-map [?\s-m] 'iconify-frame)
  (define-key global-map [?\s-n] 'make-frame)
  (define-key global-map [?\s-o] 'ns-open-file-using-panel)
  (define-key global-map [?\s-p] 'ns-print-buffer)
  (define-key global-map [?\s-q] 'save-buffers-kill-emacs)
  (define-key global-map [?\s-s] 'save-buffer)
  (define-key global-map [?\s-t] 'menu-set-font)
  (define-key global-map [?\s-u] 'revert-buffer)
  (define-key global-map [?\s-v] 'yank)
  (define-key global-map [?\s-w] 'delete-frame)
  (define-key global-map [?\s-x] 'kill-region)
  (define-key global-map [?\s-y] 'ns-paste-secondary)
  (define-key global-map [?\s-z] 'undo)
  (define-key global-map [?\s-+] 'text-scale-adjust)
  (define-key global-map [?\s-=] 'text-scale-adjust)
  (define-key global-map [?\s--] 'text-scale-adjust)
  (define-key global-map [?\s-0] 'text-scale-adjust)
  (define-key global-map [?\s-|] 'shell-command-on-region)
  (define-key global-map [s-kp-bar] 'shell-command-on-region)
  (define-key global-map [?\C-\s- ] 'ns-do-show-character-palette)
  (define-key global-map [s-right] 'move-end-of-line)
  (define-key global-map [s-left] 'move-beginning-of-line)
  (if (and (boundp 'isearch-mode-map)
           (boundp 'minibuffer-local-isearch-map))
      (neomacs--install-darwin-isearch-super-bindings)
    (eval-after-load 'isearch #'neomacs--install-darwin-isearch-super-bindings))
  (setq neomacs--darwin-super-bindings-installed t))

;; GNU's NS port installs separate bindings for the physical Cmd-Q chord
;; (`term/ns-win.el:141'), the application's `ns-power-off' non-key event
;; (`term/ns-win.el:177,195'), `ns-toggle-toolbar' (`term/ns-win.el:188,201,612-620'),
;; and the Nextstep-like Cmd (`super') keybindings (`term/ns-win.el:101-158').
;; Both Cmd-Q and `ns-power-off' initially save buffers and quit; rebinding the
;; chord must preserve the application-menu route.  Keep these dump-safe
;; defaults on Darwin, including batch/TTY sessions, as GNU's NS dump does.
(when (eq system-type 'darwin)
  (make-non-key-event 'ns-power-off)
  (global-set-key [ns-power-off] #'save-buffers-kill-emacs)
  (make-non-key-event 'ns-open-file)
  (global-set-key [ns-open-file] #'ns-find-file)
  (make-non-key-event 'ns-toggle-toolbar)
  (defun ns-toggle-toolbar (&optional frame)
    "Switch the tool bar on and off in frame FRAME.
If FRAME is nil, the change applies to the selected frame."
    (interactive)
    (modify-frame-parameters
     frame (list (cons 'tool-bar-lines
                       (if (> (or (frame-parameter frame 'tool-bar-lines) 0) 0)
                           0 1))))
    (if (not (and (boundp 'tool-bar-mode) tool-bar-mode))
        (tool-bar-mode t)))
  (global-set-key [ns-toggle-toolbar] #'ns-toggle-toolbar)
  (unless neomacs--darwin-super-bindings-installed
    (neomacs--install-darwin-super-bindings)))

;; `x-gtk-use-system-tooltips' has no C declaration in any GNU build: it is an
;; alias that term/x-win.el installs onto the `use-system-tooltips' DEFVAR_BOOL
;; in src/frame.c (term/x-win.el:1572, and term/pgtk-win.el:372 for pgtk), and
;; loadup.el preloads that file into the dump.  Aliasing rather than declaring
;; is what gives the name `use-system-tooltips' default of t, its docstring, and
;; the Boolean coercion the DEFVAR_BOOL slot performs -- a separate variable
;; here would have all three subtly wrong and would let the two names disagree.
;;
;; It is an X-window-system name: loadup.el loads term/x-win.el only under
;; `(featurep 'x)' (`lisp/loadup.el:304-309') and the NS dump loads
;; term/ns-win.el instead (`:347-356'), so GNU's NS build leaves the alias
;; unbound and `(boundp 'x-gtk-use-system-tooltips)' is nil there.
;; `system-type' is the honest dump-time proxy: Neomacs answers `(featurep 'x)'
;; and `(featurep 'ns)' nil on every host (c_features.rs), so feature-gating
;; would delete the alias from the X11 dump as well.
(unless (eq system-type 'darwin)
  (defvaralias 'x-gtk-use-system-tooltips 'use-system-tooltips))

;; GNU binds `x-file-dialog' in its toolkit builds and, where the C layer has
;; no dialog, from Lisp: the X DEFUN is registered only under USE_MOTIF ||
;; USE_GTK (xfns.c:10632-10634; the pinned reference is a GTK build),
;; w32fns.c defines it for W32 (8252), and the NS and Haiku builds bind it
;; from Lisp (`term/ns-win.el:464' over ns-read-file-name,
;; `term/haiku-win.el:329' over haiku-read-file-name; the latter ends
;; `(error "x-file-dialog on a tty frame")').  Every such build therefore
;; answers `fboundp' t in the dump, batch sessions included.
;; `minibuffer.el:4051' calls it only when `next-read-file-uses-dialog-p'
;; (guarded at :3886) says a dialog is wanted, and GNU's C predicate answers
;; t on a toolkit GUI frame (fileio.c:6556-6572, via use-dialog-box and
;; use-file-dialog).  Neomacs's backend has no native file-panel primitive, so
;; this is GNU's own Lisp arm for that case: the same name, signature and
;; argument mapping, with minibuffer completion performing the prompt.  It
;; lives here, the dump-safe preload (loadup.el:267), not in the GUI-runtime-
;; only term/neo-win.el, so batch and TTY sessions expose the same surface
;; GNU's dump does.  Because the caller may itself have been reached from
;; `read-file-name', the inner call binds `use-file-dialog' to nil: once
;; `next-read-file-uses-dialog-p' follows GNU on GUI frames, the chooser must
;; not re-enter `x-file-dialog' through `read-file-name-default'.
;;
;; The return contract is GNU's, per dialog backend (MX-4):
;;   - GTK (xfns.c:9665-9728): MUSTMATCH is cosmetic -- it only selects the
;;     OPEN vs SAVE chooser and the accept-button label, and the user can
;;     still enter a non-existing name (gtkutil.c:2634-2637); a cancelled,
;;     closed, or empty-OK dialog yields NULL, which the DEFUN turns into
;;     quit() (9721-9723, "Make Cancel equivalent to C-g").  A successful
;;     result is the decoded absolute file name (9725-9727).
;;   - NS (nsfns.m:1758-1883): a cancelled panel returns nil (1882), not a
;;     quit.  MUSTMATCH selects the Save vs Open panel (1769) but adds no
;;     explicit existence test; the panel itself only lets the user pick
;;     existing entries.
;;   - W32 (w32fns.c:8255-8542): MUSTMATCH becomes OFN_FILEMUSTEXIST and
;;     OFN_PATHMUSTEXIST (8431-8438); a cancelled dialog ends in quit()
;;     (8537-8539).
;; All three backends also return an ABSOLUTE, decoded name.  The GTK chooser
;; is local-only (gtkutil.c:2667) and its getter is
;; gtk_file_chooser_get_filename (2584-2588), an absolute path; the NS getter
;; takes [panel URL] -> [url path] (nsfns.m:177-186); W32 uses the
;; fully-qualified GetOpenFileName buffer (w32fns.c:8495-8507).  GNU's C layer
;; only decodes that name (DECODE_FILE: xfns.c:9725, nsfns.m:1876,
;; w32fns.c:8506) -- it never expands.  The minibuffer stand-in can return a
;; relative or ~-abbreviated name, so every success arm expands the choice
;; against the dialog's directory context, `dir' (the folder the GTK chooser
;; is seeded with when it is a directory: xfns.c:9704-9707).
;; GNU chooses the backend when it is built, so the choice is captured at
;; dump time here: a run-time `system-type' read would follow a let-binding of
;; that variable, which GNU's C bodies never consult.
(defvar neomacs--x-file-dialog-surface
  (cond ((eq system-type 'darwin) 'ns)
        ((memq system-type '(windows-nt cygwin ms-dos)) 'w32)
        (t 'gtk))
  "Dialog contract `x-file-dialog' follows, fixed when the dump is built.
GNU selects its file-dialog backend at build time, so rebinding
`system-type' at run time must not change the contract.")

(defun x-file-dialog (prompt dir &optional default-filename
                             mustmatch only-dir-p)
  "Read a file name using a toolkit dialog when available.
PROMPT, DIR, DEFAULT-FILENAME, MUSTMATCH and ONLY-DIR-P have the same
meaning as in GNU's `x-file-dialog'.  On macOS (`ns' surface) with an
active graphical window system, this delegates to `ns-read-file-name'
(matching GNU `lisp/term/ns-win.el').  On surfaces without a native
file panel, minibuffer completion stands in for the toolkit dialog,
with `use-file-dialog' bound to nil around it so the call cannot
re-enter this function.  The return contract follows the dialog
backend GNU builds for this surface: the GTK arm treats MUSTMATCH as
cosmetic and turns an empty or cancelled choice into a `quit' signal,
the NS arm returns nil when the panel is cancelled, and the W32 arm
enforces MUSTMATCH and quits on cancel.  A successful name is
absolute, as every GNU backend's dialog returns it: the chosen name is
expanded against DIR.  On a non-graphical frame (batch or -nw) this
signals the same error GNU's backend for this surface signals."
  (unless (display-graphic-p)
    ;; GNU's C bodies check the window system before any argument work, but
    ;; the message is backend-specific: the X DEFUN checks the selected frame
    ;; (src/frame.c:134-141, xfns.c:9688) and says "Window system frame should
    ;; be used"; the NS arm ends in ns-read-file-name's
    ;; check_window_system(NULL) (nsfns.m:1784) and says "Window system is not
    ;; in use or not initialized".  Neo's surface gives the matching answer.
    (error "%s"
           (if (eq neomacs--x-file-dialog-surface 'ns)
               "Window system is not in use or not initialized"
             "Window system frame should be used")))
  (let ((use-file-dialog nil))
    (cond
     ((eq neomacs--x-file-dialog-surface 'ns)
      (if (and (fboundp 'ns-read-file-name)
               (or (bound-and-true-p window-system)
                   (bound-and-true-p initial-window-system)
                   (frame-parameter nil 'window-system)))
          ;; Match GNU `lisp/term/ns-win.el:464-467': note that
          ;; `x-file-dialog' takes (PROMPT DIR DEFAULT-FILENAME MUSTMATCH
          ;; ONLY-DIR-P) while `ns-read-file-name' takes (PROMPT DIR
          ;; MUSTMATCH INIT DIR-ONLY-P).
          (ns-read-file-name prompt dir mustmatch default-filename only-dir-p)
        ;; Fallback stand-in when `ns-read-file-name' is unavailable (e.g.
        ;; non-macOS host exercising the `'ns' contract or tests that mock
        ;; `display-graphic-p' without an initialized window system).
        ;; ns-read-file-name returns nil for a cancelled panel, and the
        ;; minibuffer stand-in's cancel (C-g) is a `quit' signal; map it.
        (let ((file (condition-case nil
                        (read-file-name prompt dir default-filename mustmatch nil
                                        (and only-dir-p #'file-directory-p))
                      (quit nil))))
          ;; [panel URL] -> [url path] is absolute (nsfns.m:177-186).
          (and file (expand-file-name file dir)))))
     ((eq neomacs--x-file-dialog-surface 'w32)
      ;; The GetOpenFileName buffer is fully qualified (w32fns.c:8495-8507).
      (expand-file-name
       (read-file-name prompt dir default-filename mustmatch nil
                       (and only-dir-p #'file-directory-p))
       dir))
     (t
      ;; GTK: MUSTMATCH is cosmetic (gtkutil.c:2634-2637), so it is not
      ;; forwarded as a validation requirement; an empty accepted name is the
      ;; NULL the C layer turns into a quit (xfns.c:9721-9723).  A `quit'
      ;; from C-g is already GNU's answer and passes through untouched.  The
      ;; local-only chooser's getter yields an absolute path
      ;; (gtkutil.c:2584-2588).
      (let ((file (read-file-name prompt dir default-filename nil nil
                                  (and only-dir-p #'file-directory-p))))
        (if (equal file "")
            (signal 'quit nil)
          (expand-file-name file dir)))))))

;; GNU's X-capable build defines the standard X cursor font shapes in
;; term/x-win.el, which `loadup.el' preloads when `(featurep 'x)'.  Neomacs
;; preloads term/neo-win instead, but X11 clients such as XELB's
;; `xcb:cursor:load-cursor' read these constants by name to build a core-font
;; cursor, and Lisp packages `defvar' some of them (dframe.el), leaving them
;; bound to nil and unusable.  Define the same values here, in the dump, so
;; every session sees them.  Values are the standard Xcursor font indices.
;; GNU's NS dump loads term/ns-win.el instead of term/x-win.el, so these are
;; unbound there; gate them like `x-gtk-use-system-tooltips' above.
(unless (eq system-type 'darwin)
  (defconst x-pointer-X-cursor 0)
  (defconst x-pointer-arrow 2)
  (defconst x-pointer-based-arrow-down 4)
  (defconst x-pointer-based-arrow-up 6)
  (defconst x-pointer-boat 8)
  (defconst x-pointer-bogosity 10)
  (defconst x-pointer-bottom-left-corner 12)
  (defconst x-pointer-bottom-right-corner 14)
  (defconst x-pointer-bottom-side 16)
  (defconst x-pointer-bottom-tee 18)
  (defconst x-pointer-box-spiral 20)
  (defconst x-pointer-center-ptr 22)
  (defconst x-pointer-circle 24)
  (defconst x-pointer-clock 26)
  (defconst x-pointer-coffee-mug 28)
  (defconst x-pointer-cross 30)
  (defconst x-pointer-cross-reverse 32)
  (defconst x-pointer-crosshair 34)
  (defconst x-pointer-diamond-cross 36)
  (defconst x-pointer-dot 38)
  (defconst x-pointer-dotbox 40)
  (defconst x-pointer-double-arrow 42)
  (defconst x-pointer-draft-large 44)
  (defconst x-pointer-draft-small 46)
  (defconst x-pointer-draped-box 48)
  (defconst x-pointer-exchange 50)
  (defconst x-pointer-fleur 52)
  (defconst x-pointer-gobbler 54)
  (defconst x-pointer-gumby 56)
  (defconst x-pointer-hand1 58)
  (defconst x-pointer-hand2 60)
  (defconst x-pointer-heart 62)
  (defconst x-pointer-icon 64)
  (defconst x-pointer-iron-cross 66)
  (defconst x-pointer-left-ptr 68)
  (defconst x-pointer-left-side 70)
  (defconst x-pointer-left-tee 72)
  (defconst x-pointer-leftbutton 74)
  (defconst x-pointer-ll-angle 76)
  (defconst x-pointer-lr-angle 78)
  (defconst x-pointer-man 80)
  (defconst x-pointer-middlebutton 82)
  (defconst x-pointer-mouse 84)
  (defconst x-pointer-pencil 86)
  (defconst x-pointer-pirate 88)
  (defconst x-pointer-plus 90)
  (defconst x-pointer-question-arrow 92)
  (defconst x-pointer-right-ptr 94)
  (defconst x-pointer-right-side 96)
  (defconst x-pointer-right-tee 98)
  (defconst x-pointer-rightbutton 100)
  (defconst x-pointer-rtl-logo 102)
  (defconst x-pointer-sailboat 104)
  (defconst x-pointer-sb-down-arrow 106)
  (defconst x-pointer-sb-h-double-arrow 108)
  (defconst x-pointer-sb-left-arrow 110)
  (defconst x-pointer-sb-right-arrow 112)
  (defconst x-pointer-sb-up-arrow 114)
  (defconst x-pointer-sb-v-double-arrow 116)
  (defconst x-pointer-shuttle 118)
  (defconst x-pointer-sizing 120)
  (defconst x-pointer-spider 122)
  (defconst x-pointer-spraycan 124)
  (defconst x-pointer-star 126)
  (defconst x-pointer-target 128)
  (defconst x-pointer-tcross 130)
  (defconst x-pointer-top-left-arrow 132)
  (defconst x-pointer-top-left-corner 134)
  (defconst x-pointer-top-right-corner 136)
  (defconst x-pointer-top-side 138)
  (defconst x-pointer-top-tee 140)
  (defconst x-pointer-trek 142)
  (defconst x-pointer-ul-angle 144)
  (defconst x-pointer-umbrella 146)
  (defconst x-pointer-ur-angle 148)
  (defconst x-pointer-watch 150)
  (defconst x-pointer-xterm 152)
  (defconst x-pointer-invisible 65536)) ;larger than CARD16: not a valid cursor

;; GNU `x_term_init' (`src/xterm.c:30888-30907') calls `vendor-specific-keysyms'
;; with `ServerVendor(dpy)' when opening an X11 display and stores the returned
;; alist in `system-key-alist'.  GNU's X build defines it in `lisp/term/x-win.el'
;; (preloaded by `loadup.el'), whereas macOS (NS) and Windows (W32) builds do
;; not load `term/x-win.el'.  Define the exact GNU 31.1 function here for
;; X11-capable builds so opening an X11 connection populates `system-key-alist'
;; (e.g. `((65280 . remove))' on X.Org, mapping `0x1000ff00' to `remove').
(unless (memq system-type '(darwin windows-nt))
  (defun vendor-specific-keysyms (vendor)
    "Return the appropriate value of `system-key-alist' for VENDOR.
VENDOR is a string containing the name of the X Server's vendor,
as returned by `x-server-vendor'."
    (cond ((or (string-equal vendor "Hewlett-Packard Incorporated")
               (string-equal vendor "Hewlett-Packard Company"))
           '((  168 . mute-acute)
             (  169 . mute-grave)
             (  170 . mute-asciicircum)
             (  171 . mute-diaeresis)
             (  172 . mute-asciitilde)
             (  175 . lira)
             (  190 . guilder)
             (  252 . block)
             (  256 . longminus)
             (65388 . reset)
             (65389 . system)
             (65390 . user)
             (65391 . clearline)
             (65392 . insertline)
             (65393 . deleteline)
             (65394 . insertchar)
             (65395 . deletechar)
             (65396 . backtab)
             (65397 . kp-backtab)))
          ;; Fixme: What about non-X11/NeWS sun server?
          ((or (string-equal vendor "X11/NeWS - Sun Microsystems Inc.")
               (string-equal vendor "X Consortium"))
           '((392976 . f36)
             (392977 . f37)
             (393056 . req)
             ;; These are for Sun under X11R6
             (393072 . props)
             (393073 . front)
             (393074 . copy)
             (393075 . open)
             (393076 . paste)
             (393077 . cut)))
          (t
           ;; This is used by DEC's X server.
           '((65280 . remove))))))

;;; neo-preload.el ends here
