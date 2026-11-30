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
(global-set-key [XF86WakeUp] #'ignore)

(defvar isearch-mode-map)
(defvar minibuffer-local-isearch-map)
(declare-function print-buffer "lpr" ())
(declare-function ns-hide-emacs "nsfns.m" (on))
(declare-function ns-hide-others "nsfns.m" ())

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

NS-only commands from GNU `ns-win.el' are mapped as follows:
- `ns-prev-frame' (`s-~'): pure Elisp `(other-frame -1)', defined here.
- `ns-print-buffer' (`s-p'): ported verbatim from GNU `ns-win.el:625-640',
  defined here.
- `ns-do-hide-emacs' (`s-h'): calls `ns-hide-emacs', defined here.
- `ns-do-hide-others' (`s-H', `M-s-h'): calls `ns-hide-others', defined here.
- `ns-copy-including-secondary' (`s-c') -> `kill-ring-save'.
- `ns-open-file-using-panel' (`s-o') -> `find-file'.
- `ns-write-file-using-panel' (`s-S') -> `write-file'.
- `ns-popup-color-panel' (`s-C') -> `list-colors-display'.
- `ns-do-show-character-palette' (`C-s-SPC') -> `insert-char'.
- `ns-paste-secondary' (`s-y') has no Neomacs equivalent and is left unbound."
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
  (define-key global-map [?\s-C] 'list-colors-display)
  (define-key global-map [?\s-D] 'dired)
  (define-key global-map [?\s-E] 'edit-abbrevs)
  (define-key global-map [?\s-L] 'shell-command)
  (define-key global-map [?\s-M] 'manual-entry)
  (define-key global-map [?\s-S] 'write-file)
  (define-key global-map [?\s-a] 'mark-whole-buffer)
  (define-key global-map [?\s-c] 'kill-ring-save)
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
  (define-key global-map [?\s-o] 'find-file)
  (define-key global-map [?\s-p] 'ns-print-buffer)
  (define-key global-map [?\s-q] 'save-buffers-kill-emacs)
  (define-key global-map [?\s-s] 'save-buffer)
  (define-key global-map [?\s-t] 'menu-set-font)
  (define-key global-map [?\s-u] 'revert-buffer)
  (define-key global-map [?\s-v] 'yank)
  (define-key global-map [?\s-w] 'delete-frame)
  (define-key global-map [?\s-x] 'kill-region)
  (define-key global-map [?\s-z] 'undo)
  (define-key global-map [?\s-+] 'text-scale-adjust)
  (define-key global-map [?\s-=] 'text-scale-adjust)
  (define-key global-map [?\s--] 'text-scale-adjust)
  (define-key global-map [?\s-0] 'text-scale-adjust)
  (define-key global-map [?\s-|] 'shell-command-on-region)
  (define-key global-map [s-kp-bar] 'shell-command-on-region)
  (define-key global-map [?\C-\s- ] 'insert-char)
  (define-key global-map [s-right] 'move-end-of-line)
  (define-key global-map [s-left] 'move-beginning-of-line)
  (if (and (boundp 'isearch-mode-map)
           (boundp 'minibuffer-local-isearch-map))
      (neomacs--install-darwin-isearch-super-bindings)
    (eval-after-load 'isearch #'neomacs--install-darwin-isearch-super-bindings))
  (setq neomacs--darwin-super-bindings-installed t))

;; GNU's NS port installs separate bindings for the physical Cmd-Q chord
;; (`term/ns-win.el:141') and the application's `ns-power-off' non-key event
;; (`term/ns-win.el:177,195'), along with the Nextstep-like Cmd (`super')
;; keybindings (`term/ns-win.el:101-158').  Both Cmd-Q and `ns-power-off'
;; initially save buffers and quit; rebinding the chord must preserve the
;; application-menu route.  Keep these dump-safe defaults on Darwin,
;; including batch/TTY sessions, as GNU's NS dump does.
(when (eq system-type 'darwin)
  (make-non-key-event 'ns-power-off)
  (global-set-key [ns-power-off] #'save-buffers-kill-emacs)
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
  "Read a file name; the Neomacs backend has no native file panel.
PROMPT, DIR, DEFAULT-FILENAME, MUSTMATCH and ONLY-DIR-P have the same
meaning as in GNU's `x-file-dialog'; minibuffer completion stands in for
the toolkit dialog, with `use-file-dialog' bound to nil around it so the
call cannot re-enter this function.  The return contract follows the
dialog backend GNU builds for this surface: the GTK arm treats MUSTMATCH
as cosmetic and turns an empty or cancelled choice into a `quit' signal,
the NS arm returns nil when the panel is cancelled, and the W32 arm
enforces MUSTMATCH and quits on cancel.  A successful name is absolute,
as every GNU backend's dialog returns it: the chosen name is expanded
against DIR.  On a non-graphical frame (batch or -nw) this signals the
same error GNU's backend for this surface signals."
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
      ;; ns-read-file-name returns nil for a cancelled panel, and the
      ;; minibuffer stand-in's cancel (C-g) is a `quit' signal; map it.
      (let ((file (condition-case nil
                      (read-file-name prompt dir default-filename mustmatch nil
                                      (and only-dir-p #'file-directory-p))
                    (quit nil))))
        ;; [panel URL] -> [url path] is absolute (nsfns.m:177-186).
        (and file (expand-file-name file dir))))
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

;;; neo-preload.el ends here
