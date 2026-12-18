;;; neo-win.el --- parse relevant switches and set up for Neomacs  -*- lexical-binding: t -*-

;; Copyright (C) 2024-2026 Free Software Foundation, Inc.

;; Author: FSF
;; Keywords: terminals

;; This file is part of GNU Emacs.

;; GNU Emacs is free software: you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;; GNU Emacs is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with GNU Emacs.  If not, see <https://www.gnu.org/licenses/>.

;;; Commentary:

;; Neomacs is a GPU-accelerated display backend implemented in Rust.

;;; Code:

(eval-when-compile (require 'cl-lib))
(unless (featurep 'neomacs)
  (error "%s: Loading neo-win.el but not compiled with NEOMACS"
         invocation-name))

;; The GUI runtime loader loads common-win first; keep the dependency explicit
;; so loading this file directly has the same prerequisites.
(require 'term/common-win)
;; This is an implementation fragment, not a public feature: loading it must not
;; add a Neomacs-only symbol to `features'.  Reapplying its key defaults is
;; idempotent and also keeps direct source-loading robust outside a dumped image.
(load "term/neo-preload")
;; `define-minor-mode' is a MACRO, so `easy-mmode' is a compile-time
;; dependency and not a load-time one: a `:global t' mode without `:keymap'
;; expands to `defcustom' / `defun' / `add-minor-mode', all of which are
;; already in the dumped image.  No GNU `term/FOO-win.el' loads `easy-mmode'
;; -- `grep -c define-minor-mode' answers 0 for all eight of them, and the two
;; under `lisp/term/' that do have one (`tvi970.el:102', `vt100.el:41') are TTY
;; files that are never dumped -- so requiring it at load time made this file
;; the only window-system file in either editor that drags the library in.
;; `eval-when-compile' still evaluates its body when the file is loaded as
;; SOURCE, so the macro is available there too.  DIVERGENCES.md 194.
(eval-when-compile (require 'easy-mmode))
(require 'frame)
(require 'mouse)
(require 'scroll-bar)
(require 'select)
(require 'faces)
(require 'menu-bar)
(require 'fontset)

;;; NS modifier policy (issue #442).

;; GNU's macOS backend is AppKit, and it reads seven C variables at every
;; `keyDown:' to cook the window server's raw modifier flags
;; (`EV_MODIFIERS2', src/nsterm.m:397-425).  Neomacs renders through winit on
;; every platform, so this window-system file owns the Lisp surface, with
;; GNU's compiled-in defaults (nsterm.m:11568-11643).  The render thread
;; cooks the same arithmetic from a compiled policy; see
;; `neomacs-set-modifier-policy'.
;;
;; This file loads after the init file (the GUI runtime loader runs once
;; frames are being created), while GNU's ns-win.el loads in the dump, before
;; user init.  A user config that setq's the `mac-*' compatibility alias
;; before this file loads therefore carries its value across here, exactly as
;; GNU's dump-order load would have left it.

(defvar ns-alternate-modifier 'meta
  "This variable describes the behavior of the alternate or option key.
Either SYMBOL, describing the behavior for any event,
or (:ordinary SYMBOL :function SYMBOL :mouse SYMBOL), describing behavior
separately for ordinary keys, function keys, and mouse events.

Each SYMBOL is `control', `meta', `alt', `super', `hyper' or `none'.
If `none', the key is ignored by Emacs and retains its standard meaning.")

(defvar ns-right-alternate-modifier 'left
  "This variable describes the behavior of the right alternate or option key.
Either SYMBOL, describing the behavior for any event,
or (:ordinary SYMBOL :function SYMBOL :mouse SYMBOL), describing behavior
separately for ordinary keys, function keys, and mouse events.
It can also be `left' to use the value of `ns-alternate-modifier' instead.

Each SYMBOL is `control', `meta', `alt', `super', `hyper' or `none'.
If `none', the key is ignored by Emacs and retains its standard meaning.")

(defvar ns-command-modifier 'super
  "This variable describes the behavior of the command key.
Either SYMBOL, describing the behavior for any event,
or (:ordinary SYMBOL :function SYMBOL :mouse SYMBOL), describing behavior
separately for ordinary keys, function keys, and mouse events.

Each SYMBOL is `control', `meta', `alt', `super', `hyper' or `none'.
If `none', the key is ignored by Emacs and retains its standard meaning.")

(defvar ns-right-command-modifier 'left
  "This variable describes the behavior of the right command key.
Either SYMBOL, describing the behavior for any event,
or (:ordinary SYMBOL :function SYMBOL :mouse SYMBOL), describing behavior
separately for ordinary keys, function keys, and mouse events.
It can also be `left' to use the value of `ns-command-modifier' instead.

Each SYMBOL is `control', `meta', `alt', `super', `hyper' or `none'.
If `none', the key is ignored by Emacs and retains its standard meaning.")

(defvar ns-control-modifier 'control
  "This variable describes the behavior of the control key.
Either SYMBOL, describing the behavior for any event,
or (:ordinary SYMBOL :function SYMBOL :mouse SYMBOL), describing behavior
separately for ordinary keys, function keys, and mouse events.

Each SYMBOL is `control', `meta', `alt', `super', `hyper' or `none'.
If `none', the key is ignored by Emacs and retains its standard meaning.")

(defvar ns-right-control-modifier 'left
  "This variable describes the behavior of the right control key.
Either SYMBOL, describing the behavior for any event,
or (:ordinary SYMBOL :function SYMBOL :mouse SYMBOL), describing behavior
separately for ordinary keys, function keys, and mouse events.
It can also be `left' to use the value of `ns-control-modifier' instead.

Each SYMBOL is `control', `meta', `alt', `super', `hyper' or `none'.
If `none', the key is ignored by Emacs and retains its standard meaning.")

(defvar ns-function-modifier 'none
  "This variable describes the behavior of the function (fn) key.
Either SYMBOL, describing the behavior for any event,
or (:ordinary SYMBOL :function SYMBOL :mouse SYMBOL), describing behavior
separately for ordinary keys, function keys, and mouse events.

Each SYMBOL is `control', `meta', `alt', `super', `hyper' or `none'.
If `none', the key is ignored by Emacs and retains its standard meaning.")

(defun neomacs--sync-modifier-policy ()
  "Compile the NS modifier variables and ship the policy to the render thread."
  (when (fboundp 'neomacs-set-modifier-policy)
    (condition-case err
        (neomacs-set-modifier-policy)
      (error (display-warning 'neomacs
                              (format "compiling the NS modifier policy failed: %s"
                                      (error-message-string err))
                              :error)))))

(defun neomacs--queue-modifier-policy-sync (&rest _ignored)
  "Re-compile the NS modifier policy once the pending variable set lands.
Watchers run before the write (GNU: \"about to be set\", src/data.c), so the
recompile is deferred to the next event-loop turn, where every variable
reads its post-set value."
  (run-with-timer 0 nil #'neomacs--sync-modifier-policy))

(defun neomacs--setup-modifier-policy ()
  "Install the NS modifier variables and keep the render policy in sync."
  ;; GNU's second alias chain (term/ns-win.el:560-568): the `ns-option*'
  ;; names are aliases of the `ns-alternate*' variables.  This hop must
  ;; exist BEFORE the transfer below, so an init-time setq of the
  ;; `mac-option*' alias resolves into the variable the render policy
  ;; reads.
  (defvaralias 'ns-option-modifier 'ns-alternate-modifier)
  (defvaralias 'ns-right-option-modifier 'ns-right-alternate-modifier)
  ;; GNU's Choi/Mitsuharu Carbon-port compatibility aliases
  ;; (term/ns-win.el:208-215).  When a user's init file setq'd an alias
  ;; before this file loaded, move its value to the base first: GNU's
  ;; `defvaralias' only migrates an alias value to a VOID base
  ;; (eval.c:679-685), and discards it when the base already has one, but
  ;; GNU never faces that case because its aliases exist in the dump.
  (dolist (pair '((mac-command-modifier . ns-command-modifier)
                  (mac-right-command-modifier . ns-right-command-modifier)
                  (mac-control-modifier . ns-control-modifier)
                  (mac-right-control-modifier . ns-right-control-modifier)
                  (mac-option-modifier . ns-option-modifier)
                  (mac-right-option-modifier . ns-right-option-modifier)
                  (mac-function-modifier . ns-function-modifier)))
    (let ((alias (car pair))
          (base (cdr pair)))
      ;; An init-time setq of the alias wins, exactly as GNU's dump-order
      ;; load would have delivered it (the setq would have written through
      ;; the already-existing alias).
      (when (boundp alias)
        (set base (symbol-value alias)))
      (defvaralias alias base)))
  ;; Watch the base names: alias writes resolve to the base, and
  ;; `defvaralias' clears any watchers installed on the alias.
  (dolist (var '(ns-alternate-modifier ns-right-alternate-modifier
                 ns-command-modifier ns-right-command-modifier
                 ns-control-modifier ns-right-control-modifier
                 ns-function-modifier))
    (let ((watcher #'neomacs--queue-modifier-policy-sync))
      (unless (member watcher (get-variable-watchers var))
        (add-variable-watcher var watcher))))
  (neomacs--sync-modifier-policy))

(when (eq system-type 'darwin)
  (neomacs--setup-modifier-policy)

  ;; GNU `lisp/term/ns-win.el:449-456`: the Nextstep port reads user defaults
  ;; through `ns-get-resource'.  An absent entry is the symbol `unbound',
  ;; which is truthy.
  (declare-function ns-get-resource "nsfns.m" (owner name))
  (defun get-lisp-resource (arg1 arg2)
    (let ((res (ns-get-resource arg1 arg2)))
      (cond
       ((not res) 'unbound)
       ((string-equal (upcase res) "YES") t)
       ((string-equal (upcase res) "NO")  nil)
       (t (read res))))))

(defvar x-invocation-args)
(defvar x-command-line-resources)

(defun neomacs-suspend-error ()
  "Don't allow suspending if any of the frames are Neomacs frames."
  (if (let ((systems (mapcar 'window-system (frame-list))))
        (or (memq 'neo systems) (memq 'x systems)))
      (error "Cannot suspend Emacs while a Neomacs GUI frame exists")))

(defalias 'x-win-suspend-error #'neomacs-suspend-error)

(defvar neomacs-initialized nil
  "Non-nil if Neomacs windowing has been initialized.")

(declare-function x-focus-frame "frame.c" (frame &optional noactivate))
(declare-function x-handle-args "common-win" (args))
(declare-function x-open-connection "neomacsfns.c"
                  (display &optional xrm-string must-succeed))
(defvar initial-window-system)
(defvar neomacs--native-window-system)

;; `x-display-name' is NOT re-declared here.  It belongs to
;; `term/common-win.el' (:145), which this file requires above and which
;; `lisp/loadup.el' now preloads, exactly as GNU's six window-system branches
;; do -- and no `term/FOO-win.el' in GNU re-declares it either; `term/x-win.el'
;; only writes `(defvar x-display-name)' at :1223, the value-less form that
;; silences the compiler.  A second `defvar' WITH a docstring is not a no-op:
;; `internal--define-uninitialized-variable' (src/eval.c:911) installs the
;; docstring unconditionally, so the copy that used to sit here -- "The display
;; name specifying the display to connect to." -- overwrote GNU's text ("The
;; name of the window display on which Emacs was started ...") the moment a GUI
;; frame opened.  DIVERGENCES.md 179.

(add-to-list 'display-format-alist '(".*" . neo))

(defvar neomacs--focus-retry-timer nil
  "Timer retrying X input focus while the initial frame's window id is pending.")

(defun neomacs--focus-initial-gui-frame ()
  "Move X input focus to the selected GUI frame once its window id exists.
Return non-nil when focus was requested or deliberately skipped, nil while the
native window is still being realized on the render thread."
  (let ((frame (selected-frame)))
    (when (display-graphic-p frame)
      (cond
       ;; GNU honors `no-focus-on-map' by not focusing the frame when it is
       ;; mapped. Treat that as completed setup so no retry timer starts.
       ((frame-parameter frame 'no-focus-on-map) t)
       ((frame-parameter frame 'window-id)
        (condition-case nil
            (x-focus-frame frame)
          (error nil))
        t)))))

(defun neomacs--focus-initial-gui-frame-maybe ()
  "Retry `neomacs--focus-initial-gui-frame' until it succeeds, then stop."
  (when (neomacs--focus-initial-gui-frame)
    (when neomacs--focus-retry-timer
      (cancel-timer neomacs--focus-retry-timer)
      (setq neomacs--focus-retry-timer nil))))

(defun neomacs--focus-initial-gui-frame-setup ()
  "Give the initial GUI frame X input focus, matching GNU frame creation.
GNU calls `x_focus_frame' while creating a frame, so the frame already holds
X input focus before user code runs.  Neomacs realizes the native window
asynchronously on the render thread, so request focus here once the window id
is published.  Without it, no one focuses the frame when a window manager
such as EXWM was started during command-line processing (for example
`neomacs -f exwm-wm-mode' before the frame existed), and all keyboard input
is lost."
  (when (and (eq 'x (bound-and-true-p neomacs--native-window-system))
             (not (neomacs--focus-initial-gui-frame)))
    (setq neomacs--focus-retry-timer
          (run-with-timer 0.05 0.05 #'neomacs--focus-initial-gui-frame-maybe))))

(declare-function neomacs-effects--set "neomacs-effects" (effect property value))

(defun neomacs--window-setup ()
  "Finish Neomacs GUI setup after GNU startup completes frame setup."
  (remove-hook 'window-setup-hook #'neomacs--window-setup)

  ;; GNU focuses a frame as part of creating it; Neomacs realizes the native
  ;; window asynchronously, so do the equivalent once the id is available.
  (neomacs--focus-initial-gui-frame-setup)

  ;; Cursor blinking is handled by the render thread.  Sync blink state to
  ;; the render thread and suppress the Emacs-side blink timer.
  (neomacs--setup-cursor-blink)

  ;; Republish in case a defcustom's :set ran before the renderer could
  ;; accept it.  These match the renderer's stock snapshot, and a value set
  ;; from the init file replaces that snapshot once the display can take it.
  (when (and (boundp 'neomacs-visual-effects-mode)
             (fboundp 'neomacs-effects--set))
    (neomacs-effects--set 'visual-effects :enabled
                          (default-value 'neomacs-visual-effects-mode)))
  (when (and (boundp 'neomacs-window-animations-enabled)
             (fboundp 'neomacs-effects--set))
    (neomacs-effects--set 'window-animations :enabled
                          (default-value 'neomacs-window-animations-enabled)))
  ;; Same reason as `enabled': a `:set' that ran before the renderer existed
  ;; was dropped, and the mode's `:init-value' does not run the body.
  (when (and (boundp 'neomacs-window-animations-damping-ratio)
             (fboundp 'neomacs-effects--set))
    (neomacs-effects--set 'window-animations :damping-ratio
                          (default-value 'neomacs-window-animations-damping-ratio)))
  (when (and (boundp 'neomacs-window-animations-stiffness)
             (fboundp 'neomacs-effects--set))
    (neomacs-effects--set 'window-animations :stiffness
                          (default-value 'neomacs-window-animations-stiffness)))
  (when (and (boundp 'neomacs-buffer-transition-enabled)
             (fboundp 'neomacs-effects--set))
    (neomacs-effects--set 'buffer-transition :enabled
                          (default-value 'neomacs-buffer-transition-enabled)))

  ;; Enable pixel-precise scrolling for smooth touchpad support while
  ;; preserving `make-cursor-line-fully-visible' (GNU default t) so
  ;; `-Q' matches GNU Emacs cursor-row scrolling semantics.
  (when (fboundp 'pixel-scroll-precision-mode)
    (let ((saved (default-value 'make-cursor-line-fully-visible)))
      (pixel-scroll-precision-mode 1)
      (setq-default make-cursor-line-fully-visible saved))))

;; Do the actual window system setup here.
(cl-defmethod window-system-initialization (&context (window-system neo)
                                            &optional display)
  "Initialize the Neomacs window system.
WINDOW-SYSTEM is, aptly, `neo'.
DISPLAY is the name of the display Emacs should connect to."
  (cl-assert (not neomacs-initialized))

  ;; Make sure we have a valid resource name.
  (when (boundp 'x-resource-name)
    (unless (stringp x-resource-name)
      (let (i)
	(setq x-resource-name (copy-sequence invocation-name))
	;; Change any . or * characters in x-resource-name to hyphens.
	(while (setq i (string-match "[.*]" x-resource-name))
	  (aset x-resource-name i ?-)))))

  ;; The ordinary GUI's native connection supplies x-display-name before
  ;; handle-args; an explicit display argument still takes precedence.
  ;; Daemons start unseeded, and follow the native backend's Wayland-first
  ;; choice at each environment level. An inherited anonymous socket does
  ;; not invent a display name for a later direct make-frame request.
  (x-open-connection (or display
                        (and (not (daemonp)) x-display-name)
                        (setq x-display-name
                              (if (daemonp)
                                  (or (cl-loop
                                       for frame in (list (selected-frame) nil)
                                       thereis (cl-loop
                                                for variable in '("WAYLAND_DISPLAY" "DISPLAY")
                                                for value = (getenv variable frame)
                                                when (and value (> (length value) 0))
                                                return value))
                                      (error "Please specify display"))
                                (or (getenv "DISPLAY" (selected-frame))
                                    (getenv "DISPLAY")))))
		     x-command-line-resources
		     ;; Exit Emacs with fatal error if this fails and we
                     ;; are the initial display.
		     (eq initial-window-system 'neo))

  ;; Setup the default fontset.
  (create-default-fontset)
  ;; Create the standard fontset.
  (condition-case err
      (create-fontset-from-fontset-spec standard-fontset-spec t)
    (error (display-warning
            'initialization
            (format "Creation of the standard fontset failed: %s" err)
            :error)))

  ;; Create fontsets specified in X resources "Fontset-N" (N is 0, 1, ...).
  (create-fontset-from-x-resource)

  ;; GNU `lisp/term/ns-win.el:857`: the NS port shows the menu bar in the
  ;; system menu bar, so window-system initialization turns Menu Bar mode on
  ;; after early-init, honoring the "Menus" default.  `menu-bar-mode' then
  ;; sets `menu-bar-lines' on every frame and rewrites an entry that
  ;; early-init left in `default-frame-alist' (lisp/menu-bar.el:2635-2644).
  (when (eq system-type 'darwin)
    (menu-bar-mode (if (get-lisp-resource nil "Menus") 1 -1)))

  (add-hook 'suspend-hook #'neomacs-suspend-error)
  (add-hook 'window-setup-hook #'neomacs--window-setup)

  (setq neomacs-initialized t)
  ;; Neomacs's native GUI is the X11 backend: GUI frames already report `x'
  ;; from `framep', but the `window-system'/`initial-window-system' variables
  ;; are `neo'.  X11 clients such as EXWM create frames with
  ;; `(window-system . x)'; mark `x' initialized here so `make-frame' routes
  ;; those requests to the native frame creation below instead of trying to
  ;; initialize X through the (unloaded) `term/x-win.el' and signalling
  ;; `cl-no-applicable-method' on `window-system-initialization'.
  (put 'neo 'window-system-initialized t)
  (put 'x 'window-system-initialized t)
  ;; Neomacs's native GUI runs on X11, so report `x' as the initial window
  ;; system once setup has happened.  GNU exposes `x' here, and X11 clients
  ;; branch on it: EXWM defers its first `exwm--init' to `window-setup-hook'
  ;; only when `(eq initial-window-system 'x)', and otherwise installs it on
  ;; `after-make-frame-functions' -- which never runs for the initial frame,
  ;; so EXWM would silently never start.  The window-system dispatch above
  ;; already ran as `neo' (keeping the startup feature check happy), so
  ;; flipping the variable afterwards gives client code the GNU value.
  (when (eq 'x (bound-and-true-p neomacs--native-window-system))
    (setq initial-window-system 'x)))

;; Handle args function (required by common-win)
(cl-defmethod handle-args-function (args &context (window-system neo))
  (x-handle-args args))

;; Frame creation for Neomacs
;; Use x-create-frame-with-faces to properly initialize faces with colors
(cl-defmethod frame-creation-function (params &context (window-system neo))
  (x-create-frame-with-faces params))

;; Accept an explicitly requested X window system.  GNU's X build gets this
;; method from `term/x-win.el', which `loadup.el' only loads for
;; `(featurep 'x)' -- false here because Neomacs reports `neo'.  X11 clients
;; such as EXWM pass `(window-system . x)' to `make-frame'; route that to the
;; same native frame creation as the `neo' default.
(cl-defmethod frame-creation-function (params &context (window-system x))
  (x-create-frame-with-faces params))

;; Typed visual configuration owned by the Rust display protocol.
(declare-function neomacs--effect-set "neomacsterm.c" (effect &rest properties))
(declare-function neomacs-effect-get "neomacsterm.c" (effect))
(declare-function neomacs-effect-schema "neomacsterm.c" (effect))
(declare-function neomacs--effects-apply "neomacsterm.c" (profile))
(declare-function neomacs-effect-names "neomacsterm.c" (&optional scope))

;; Clipboard integration (legacy text primitives retained for callers)
(declare-function neomacs-clipboard-set "neomacsfns.c" (text))
(declare-function neomacs-clipboard-get "neomacsfns.c" ())

;; Primary selection integration (legacy text primitives retained)
(declare-function neomacs-primary-selection-set "neomacsfns.c" (text))
(declare-function neomacs-primary-selection-get "neomacsfns.c" ())
(declare-function neomacs-primary-selection-owner "neomacsfns.c" ())

;; Target-aware selection primitives.
(declare-function neomacs-selection-get "neomacsfns.c" (selection target))
(declare-function neomacs-selection-set "neomacsfns.c" (selection offer))
(declare-function neomacs-selection-exists-p "neomacsfns.c" (selection))
(declare-function neomacs-selection-owner "neomacsfns.c" (selection))

(defvar neomacs--last-cursor-blink-sync nil
  "Last `(ENABLED . INTERVAL)' state mirrored by `neomacs--sync-cursor-blink'.")

(defun neomacs--cursor-blink-mirror-state ()
  "Return the current `(ENABLED . INTERVAL)' mirror state for cursor blinking."
  (cons (and (boundp 'blink-cursor-mode) blink-cursor-mode t)
        (if (boundp 'blink-cursor-interval) blink-cursor-interval 0.5)))

(defun neomacs--sync-cursor-blink (&optional force)
  "Sync `blink-cursor-mode' state to the render thread when changed.
When FORCE is non-nil, always publish even if the state matches
`neomacs--last-cursor-blink-sync'."
  (when (fboundp 'neomacs--effect-set)
    (let* ((state (neomacs--cursor-blink-mirror-state))
           (enabled (car state))
           (interval (cdr state)))
      (when (or force (not (equal state neomacs--last-cursor-blink-sync)))
        (neomacs--effect-set 'cursor-blink :enabled enabled :interval interval)
        (setq neomacs--last-cursor-blink-sync state)))))

(defun neomacs--cancel-core-cursor-blink-timers ()
  "Cancel GNU Lisp cursor blink timers.
Neomacs renders cursor blink in the Rust render thread, so the Lisp timers
should not keep waking the command loop while Emacs is otherwise idle."
  (when (and (boundp 'blink-cursor-timer) blink-cursor-timer)
    (cancel-timer blink-cursor-timer)
    (setq blink-cursor-timer nil))
  (when (and (boundp 'blink-cursor-idle-timer) blink-cursor-idle-timer)
    (cancel-timer blink-cursor-idle-timer)
    (setq blink-cursor-idle-timer nil)))

(defun neomacs--blink-cursor-check ()
  "Neomacs replacement for `blink-cursor-check'.
Return the same focus/mode predicate as GNU, but leave visual blinking to the
render thread instead of creating Lisp timers."
  (remove-hook 'post-command-hook #'blink-cursor-check)
  (neomacs--cancel-core-cursor-blink-timers)
  (neomacs--sync-cursor-blink)
  (blink-cursor--should-blink))

(defun neomacs--blink-cursor-start ()
  "Neomacs replacement for `blink-cursor-start'."
  (neomacs--blink-cursor-check))

(defun neomacs--blink-cursor-start-idle-timer ()
  "Neomacs replacement for `blink-cursor--start-idle-timer'."
  (neomacs--blink-cursor-check))

(defun neomacs--blink-cursor-start-timer ()
  "Neomacs replacement for `blink-cursor--start-timer'."
  (neomacs--blink-cursor-check))

(defun neomacs--blink-cursor-timer-function ()
  "Neomacs replacement for `blink-cursor-timer-function'."
  (neomacs--blink-cursor-check)
  nil)

(defun neomacs--sync-cursor-blink-after-mode (&rest _)
  "Sync render-thread cursor blink after `blink-cursor-mode' changes."
  (neomacs--cancel-core-cursor-blink-timers)
  (neomacs--sync-cursor-blink t))

(defun neomacs--override-cursor-blink-function (symbol function)
  "Install FUNCTION as Neomacs override advice for SYMBOL."
  (advice-remove symbol function)
  (advice-add symbol :override function `((name . ,function))))

(defun neomacs--setup-cursor-blink ()
  "Set up render-thread cursor blinking.
Syncs current blink state and advises `blink-cursor-mode' for future changes.
Also suppresses the Emacs-side blink timer since the render thread handles it."
  (neomacs--cancel-core-cursor-blink-timers)
  (neomacs--override-cursor-blink-function
   'blink-cursor-check #'neomacs--blink-cursor-check)
  (neomacs--override-cursor-blink-function
   'blink-cursor-start #'neomacs--blink-cursor-start)
  (neomacs--override-cursor-blink-function
   'blink-cursor--start-idle-timer #'neomacs--blink-cursor-start-idle-timer)
  (neomacs--override-cursor-blink-function
   'blink-cursor--start-timer #'neomacs--blink-cursor-start-timer)
  (neomacs--override-cursor-blink-function
   'blink-cursor-timer-function #'neomacs--blink-cursor-timer-function)
  (when (fboundp 'blink-cursor-mode)
    (advice-remove 'blink-cursor-mode #'neomacs--sync-cursor-blink-after-mode)
    (advice-add 'blink-cursor-mode :after
                #'neomacs--sync-cursor-blink-after-mode
                '((name . neomacs-sync-blink))))
  ;; Non-forced sync at setup: `neomacs--last-cursor-blink-sync' starts nil, so
  ;; normal startup still publishes the initial `blink-cursor-mode' state while
  ;; preserving a direct `(setopt neomacs-cursor-blink-enabled ...)' override
  ;; set earlier in `init.el' before `window-setup-hook' runs (#840 W3 F1).
  (neomacs--sync-cursor-blink))

(defun x-clipboard-yank ()
  "Insert the clipboard contents, or the last stretch of killed text."
  (declare (obsolete clipboard-yank "25.1"))
  (interactive "*")
  (let ((clipboard-text (gui--selection-value-internal 'CLIPBOARD))
        (select-enable-clipboard t))
    (when (and clipboard-text (> (length clipboard-text) 0))
      ;; Avoid asserting ownership of CLIPBOARD, which will cause
      ;; `gui-selection-value' to return nil in the future.
      (let ((select-enable-clipboard nil))
        (kill-new clipboard-text)))
    (yank)))

;; Selection protocol (CLIPBOARD + PRIMARY + arbitrary named selections)
;;
;; Mirrors GNU pgtk's selection model: the Lisp layer owns the local
;; selection value and runs `selection-converter-alist' for target
;; conversion, while the Rust display runtime transports typed
;; target/MIME values and handles native ownership.

(require 'select nil t)

(defvar neo--local-selection-alist nil
  "Alist of `(SELECTION VALUE TIMESTAMP FRAME GENERATION)' for selections we own.
`VALUE' is the Lisp object stored by `gui-backend-set-selection', preserved
verbatim so own-selection reads keep `eq' identity and text properties.
GENERATION is the monotonic ownership id echoed back by native selection
loss/refresh events so stale events cannot clear a newer value.")

(defvar neo--selection-generation-counter 0
  "Monotonic generation assigned to each locally stored selection value.")

(defun neo--next-selection-generation ()
  "Return a fresh monotonic selection ownership generation."
  (setq neo--selection-generation-counter
        (1+ neo--selection-generation-counter)))

(declare-function w32--set-selection "w32-win.el" (type value))
(declare-function w32--get-selection "w32-win.el" (&optional type data-type))
(declare-function w32--selection-owner-p "w32-win.el" (selection))
(declare-function w32-selection-exists-p "w32select.c"
                  (&optional selection terminal))

(defun neo--clean-local-selection-data (obj)
  "Normalize converted local selection data like GNU `clean_local_selection_data'."
  (cond
   ((and (consp obj)
         (integerp (car obj))
         (consp (cdr obj))
         (fixnump (cadr obj))
         (null (cddr obj)))
    (neo--clean-local-selection-data (cons (car obj) (cadr obj))))
   ((and (consp obj) (integerp (car obj)) (fixnump (cdr obj)))
    (let ((car (car obj)))
      (cond
       ((= car 0) (cdr obj))
       ((= car -1) (- (cdr obj)))
       (t obj))))
   ((vectorp obj)
    (let ((n (length obj)))
      (if (= n 1)
          (neo--clean-local-selection-data (aref obj 0))
        (let ((copy (make-vector n nil)))
          (dotimes (i n copy)
            (aset copy i (neo--clean-local-selection-data (aref obj i))))))))
   (t obj)))

(defun neo--get-local-selection (selection-symbol target-type local-request)
  "Resolve TARGET-TYPE against our local SELECTION-SYMBOL value.
LOCAL-REQUEST mirrors GNU `pgtk_get_local_selection': converters receive nil
for the type when the request is local.  Returns nil when no converter
serves TARGET-TYPE."
  (let ((entry (assq selection-symbol neo--local-selection-alist)))
    (when entry
      (if (eq target-type 'TIMESTAMP)
          (nth 2 entry)
        (let* ((value (nth 1 entry))
               (handler (cdr (assq target-type selection-converter-alist)))
               (handler-fn (if (consp handler) (cdr handler) handler))
               (input value))
          (when (stringp input)
            (let ((prop (get-text-property 0 target-type input)))
              (when prop (setq input prop))))
          (when handler-fn
            ;; Non-local conversion may encode in place (for example
            ;; xselect--encode-string removes `composition' from its input);
            ;; convert a copy so the stored local object stays intact.
            (unless local-request
              (when (stringp input)
                (setq input (substring input 0))))
            (funcall handler-fn selection-symbol
                     (if local-request nil target-type)
                     input)))))))

(defun neo--clean-local-selection-value (value)
  "Unwrap GNU `(TYPE . DATA)' and clean VALUE for a local selection read.
Mirrors the symbolic-pair unwrap in `pgtk-get-selection-internal' before
`clean_local_selection_data'."
  (when (and (consp value) (symbolp (car value)))
    (let ((data (cdr value)))
      (setq value (if (and (consp data) (null (cdr data)))
                      (car data)
                    data))))
  (neo--clean-local-selection-data value))

(defun neo--utf8-bytes-valid-p (bytes)
  "Return non-nil when unibyte BYTES decode as valid UTF-8."
  (let ((decoded (decode-coding-string bytes 'utf-8)))
    (catch 'invalid
      (dotimes (i (length decoded) t)
        (when (>= (logand (aref decoded i) #x3FFFFF) #x3FFF00)
          (throw 'invalid nil))))))

(defun neo--selection-text-payload (value)
  "Return VALUE's plain text encoded as valid UTF-8 bytes, or nil.
Mirrors the text extraction in GNU `xselect-convert-to-string' for strings,
marker pairs, and overlays without applying a wire-target charset."
  (let ((str (cond ((stringp value) value)
                   ((setq value (xselect--selection-bounds value))
                    (with-current-buffer (nth 2 value)
                      (when (and (>= (nth 0 value) (point-min))
                                 (<= (nth 1 value) (point-max)))
                        (buffer-substring (nth 0 value) (nth 1 value))))))))
    (when str
      (let ((encoded (encode-coding-string str 'utf-8)))
        (when (neo--utf8-bytes-valid-p encoded)
          encoded)))))

(defun neo--text-selection-target-p (target)
  "Return non-nil when TARGET is a text target."
  (and (memq target '(STRING UTF8_STRING TEXT COMPOUND_TEXT C_STRING
                      text/plain text/plain\;charset=utf-8))
       t))

(defun neo--selection-target-text (value target-type)
  "Return VALUE's text for TARGET-TYPE as valid UTF-8 bytes, or nil.
Applies GNU's string target-property substitution before extracting text."
  (let ((input value))
    (when (stringp input)
      (let ((prop (get-text-property 0 target-type input)))
        (when prop (setq input prop))))
    (neo--selection-text-payload input)))

(defun neo--dynamic-selection-value-p (value &optional depth memo)
  "Return non-nil when VALUE's conversion must run at selection-request time.
Fixed strings are converted once into the published offer; marker pairs,
overlays, buffers, and vectors containing one stay live.  A string with a
target text property whose effective converter input is itself live also
stays dynamic, matching `neo--get-local-selection' substitution, which
applies one target-property substitution per conversion."
  (let ((depth (or depth 0))
        (memo (or memo (make-hash-table :test 'eq)))
        (missing (make-symbol "missing")))
    (cond
     ((stringp value)
      (let ((cached (gethash value memo missing)))
        (if (not (eq cached missing))
            cached
          (let ((targets selection-converter-alist)
                (dynamic nil))
            (while (and targets (not dynamic))
              (let* ((target (car (car targets)))
                     (prop (get-text-property 0 target value)))
                (when (and prop
                           (not (eq prop value))
                           ;; Conversion substitutes the target property
                           ;; exactly once: a replacement string is encoded
                           ;; as a fixed string, while any other live object
                           ;; (marker pair, overlay, buffer, vector) needs
                           ;; request-time conversion.
                           (not (stringp prop)))
                  (setq dynamic t)))
              (setq targets (cdr targets)))
            (puthash value dynamic memo)
            dynamic))))
     ((vectorp value)
      (if (>= depth 16)
          nil
        (let* ((entries (gethash value memo))
               (cached (and (listp entries) (assq depth entries))))
          (if cached
              (cdr cached)
            (let ((dynamic nil)
                  (i 0)
                  (len (length value)))
              (while (and (< i len) (not dynamic))
                (when (neo--dynamic-selection-value-p
                       (aref value i) (1+ depth) memo)
                  (setq dynamic t))
                (setq i (1+ i)))
              (puthash value
                       (cons (cons depth dynamic)
                             (if (listp entries) entries nil))
                       memo)
              dynamic)))))
     (t t))))

(defun neo--selection-refresh-offer (selection &optional generation)
  "Reconvert SELECTION's local value now for an external selection request.
When GENERATION is non-nil, only answer when the local value still has that
ownership generation.  Return nil when this process no longer owns SELECTION
or conversion fails."
  (let* ((selection (or selection 'PRIMARY))
         (entry (assq selection neo--local-selection-alist))
         (current-generation (and entry (nth 4 entry))))
    (when (and entry
               (or (null generation)
                   (eql current-generation generation)))
      (condition-case nil
          (neo--selection-offer selection (nth 1 entry))
        (error nil)))))

(defun neo--selection-refresh-target (selection target &optional generation)
  "Reconvert only TARGET for SELECTION's local value for an owned read.
When GENERATION is non-nil, only answer when the local value still has that
ownership generation.  Return a one-entry offer list on success, nil when
TARGET is unavailable, or a sentinel symbol when the entry is absent, stale,
or conversion failed.  Unlike `neo--selection-refresh-offer', this runs only
TARGET's converter so an unrelated converter cannot block the read."
  (let* ((selection (or selection 'PRIMARY))
         (entry (assq selection neo--local-selection-alist))
         (current-generation (and entry (nth 4 entry))))
    (if (not (and entry
                  (or (null generation)
                      (eql current-generation generation))))
        'neo--selection-no-entry
      (condition-case nil
          (let ((converted (neo--get-local-selection selection target nil)))
            (if (not converted)
                nil
              (let* ((handler (cdr (assq target selection-converter-alist)))
                     (handler-fn (if (consp handler) (cdr handler) handler))
                     (entries (list (cons target converted))))
                (when (and (memq target '(STRING UTF8_STRING TEXT COMPOUND_TEXT
                                             C_STRING text/plain
                                             text/plain\;charset=utf-8))
                           (eq handler-fn 'xselect-convert-to-string))
                  (let ((text (condition-case nil
                                  (neo--selection-target-text (nth 1 entry) target)
                                (error nil))))
                    (when (and text (stringp text))
                      (push (cons '_NEOMACS_DECODED_TEXT text) entries))))
                entries)))
        (error 'neo--selection-refresh-failed)))))

(defun neo--handle-lost-selection (selection &optional generation)
  "Handle losing ownership of SELECTION from the native display backend.
Ignore a stale loss event whose GENERATION does not match the current local
selection.  Otherwise clear the local selection cache before running
`x-lost-selection-functions' with SELECTION, mirroring GNU's selection-clear
path."
  (let* ((selection (or selection 'PRIMARY))
         (entry (assq selection neo--local-selection-alist)))
    (when (or (null generation)
              (null entry)
              (eql (nth 4 entry) generation))
      (setq neo--local-selection-alist
            (assq-delete-all selection neo--local-selection-alist))
      (when (boundp 'x-lost-selection-functions)
        (run-hook-with-args 'x-lost-selection-functions selection)))))

(defun neo--selection-offer (selection value)
  "Build the renderer target snapshot for SELECTION with VALUE.
Targets come from GNU's `selection-converter-alist' availability rules and
each value is produced through the GNU converter, so encoding, coding
systems and `(TYPE . DATA)' overrides stay in Lisp."
  (let ((targets (xselect-convert-to-targets selection 'TARGETS value))
        (shared-text nil)
        (has-text nil)
        (metadata-ok t)
        (i 0)
        entries)
    (while (< i (length targets))
      (let ((target (aref targets i)))
        (unless (memq target '(TARGETS TIMESTAMP MULTIPLE SAVE_TARGETS
                              DELETE _EMACS_INTERNAL))
          (let* ((handler (cdr (assq target selection-converter-alist)))
                 (handler-fn (if (consp handler) (cdr handler) handler))
                 (converted (condition-case nil
                                (neo--get-local-selection selection target nil)
                              (error nil))))
            (when converted
              (when (memq target '(STRING UTF8_STRING TEXT COMPOUND_TEXT C_STRING
                                   text/plain text/plain\;charset=utf-8))
                (if (eq handler-fn 'xselect-convert-to-string)
                    (let ((text (condition-case nil
                                    (neo--selection-target-text value target)
                                  (error nil))))
                      (if text
                          (if has-text
                              (unless (equal shared-text text)
                                (setq metadata-ok nil))
                            (setq shared-text text
                                  has-text t))
                        (setq metadata-ok nil)))
                  (setq metadata-ok nil)))
              (push (cons target converted) entries)))))
      (setq i (1+ i)))
    (let ((entries (nreverse entries)))
      (when (and metadata-ok has-text (stringp shared-text))
        (push (cons '_NEOMACS_DECODED_TEXT shared-text) entries))
      entries)))

(defun neo--gui-backend-set-selection (selection value)
  "Set SELECTION to VALUE on the Neomacs display.
SELECTION is a symbol like `CLIPBOARD', `PRIMARY', or a named selection."
  (if (and (eq system-type 'windows-nt)
           (fboundp 'w32-set-clipboard-data))
      (w32--set-selection selection value)
    (let* ((selection (or selection 'PRIMARY))
           (generation (and value (neo--next-selection-generation))))
      (setq neo--local-selection-alist
            (assq-delete-all selection neo--local-selection-alist))
      (if value
          (progn
            (push (list selection value (time-convert nil 'integer)
                        (ignore-errors (selected-frame))
                        generation)
                  neo--local-selection-alist)
            (when (fboundp 'neomacs-selection-set)
              (neomacs-selection-set
               selection
               (neo--selection-offer selection value)
               (neo--dynamic-selection-value-p value)
               generation)))
        (when (fboundp 'neomacs-selection-set)
          (neomacs-selection-set selection nil))))))

(cl-defmethod gui-backend-set-selection (selection value
                                         &context (window-system neo))
  "Call the native Neomacs selection backend."
  (neo--gui-backend-set-selection selection value))

;; Neomacs's X11 backend reports the GNU-compatible window system `x'
;; so clients such as EXWM can identify its frames, but its selection host
;; is still the native Neomacs selection service rather than GNU's
;; xselect.c stub path.
(cl-defmethod gui-backend-set-selection (selection value
                                         &context (window-system x))
  "Call the native Neomacs selection backend."
  (neo--gui-backend-set-selection selection value))

(defun neo--gui-backend-selection-owner-p (selection)
  "Return non-nil if this Emacs owns SELECTION on the Neomacs display.
nil means PRIMARY, as in GNU.  Local ownership follows GNU pgtk's local
selection alist; the native backend supplies the authoritative answer when
it can observe owners (Wayland PRIMARY, foreign takeovers)."
  (if (and (eq system-type 'windows-nt)
           (fboundp 'w32-get-clipboard-data))
      (w32--selection-owner-p selection)
    (let ((selection (or selection 'PRIMARY)))
      (if (fboundp 'neomacs-selection-owner)
          (eq (neomacs-selection-owner selection) 'this-process)
        (and (assq selection neo--local-selection-alist) t)))))

(cl-defmethod gui-backend-selection-owner-p (selection
                                             &context (window-system neo))
  "Call the native Neomacs selection backend."
  (neo--gui-backend-selection-owner-p selection))

;; Neomacs's X11 backend reports the GNU-compatible window system `x'
;; so clients such as EXWM can identify its frames, but its selection host
;; is still the native Neomacs selection service rather than GNU's
;; xselect.c stub path.
(cl-defmethod gui-backend-selection-owner-p (selection
                                             &context (window-system x))
  "Call the native Neomacs selection backend."
  (neo--gui-backend-selection-owner-p selection))

(defun neo--gui-backend-get-selection (selection-symbol target-type
                                      &optional _time-stamp _terminal)
  "Get the value of SELECTION-SYMBOL for TARGET-TYPE from the Neomacs display.
TARGET-TYPE is any symbol target (including `TARGETS', `TIMESTAMP', and
arbitrary MIME targets); the local selection is converted first with GNU
`selection-converter-alist', then the foreign owner is queried.

On Windows (`windows-nt'), delegate directly to GNU's `w32--get-selection'
so GUI, TTY, and batch frames share the exact `w32select.c' protocol.

Foreign format-8 data arrives as a unibyte string tagged with
`foreign-selection'.  For `STRING' and `TEXT' on non-X backends decode here
with GNU's undecided-EOL coding rules; other targets keep the tag so
unmodified `lisp/select.el' applies GNU decoding/retagging (and leaves
non-text MIME data raw)."
  (if (and (eq system-type 'windows-nt)
           (fboundp 'w32-get-clipboard-data))
      (w32--get-selection selection-symbol target-type)
    (let* ((selection (or selection-symbol 'PRIMARY))
           (target (or target-type 'STRING))
           (owner-available (fboundp 'neomacs-selection-owner))
           (owner (and owner-available (neomacs-selection-owner selection)))
           (entry (assq selection neo--local-selection-alist))
           (text-target (neo--text-selection-target-p target))
           (meta-target (memq target '(TARGETS TIMESTAMP))))
      (when (and entry (memq owner '(other-process none)))
        (setq neo--local-selection-alist
              (assq-delete-all selection neo--local-selection-alist))
        (setq entry nil))
      (let ((local (when (and entry
                             (or (not owner-available)
                                 (eq owner 'this-process)
                                 (and (eq owner 'unknown)
                                      (or meta-target (not text-target)))))
                     (neo--get-local-selection selection target t))))
        (if local
            (neo--clean-local-selection-value local)
          (let ((raw (when (fboundp 'neomacs-selection-get)
                       (neomacs-selection-get selection target))))
            (cond
             ((null raw)
              (when (and entry owner-available
                           (not (eq owner 'this-process))
                           (not meta-target)
                           (not (and (eq owner 'unknown) (not text-target))))
                (setq neo--local-selection-alist
                      (assq-delete-all selection neo--local-selection-alist)))
              nil)
             ((vectorp raw) raw)
             ((and (stringp raw)
                   (get-text-property 0 'foreign-selection raw))
              (setq neo--local-selection-alist
                    (assq-delete-all selection neo--local-selection-alist))
              (if (memq target '(STRING TEXT))
                  (let* ((wire-tag (get-text-property 0 'foreign-selection raw))
                         (coding (or next-selection-coding-system
                                     selection-coding-system
                                     (cond
                                      ((eq wire-tag 'STRING) 'iso-8859-1)
                                      ((eq wire-tag 'COMPOUND_TEXT)
                                       'compound-text-with-extensions)
                                      (t 'utf-8)))))
                    (prog1 (decode-coding-string raw coding)
                      (setq next-selection-coding-system nil)))
                raw))
             (t
              (let ((entry (cdr (assq selection neo--local-selection-alist))))
                (if (and entry
                         (stringp raw)
                         (stringp (car entry))
                         (string= (car entry) raw)
                         (not (get-text-property 0 'foreign-selection
                                                 (car entry))))
                    (car entry)
                  (when (and (assq selection neo--local-selection-alist)
                             owner-available
                             (not (eq owner 'this-process))
                             (not (and (eq owner 'unknown) (not text-target))))
                    (setq neo--local-selection-alist
                          (assq-delete-all selection neo--local-selection-alist)))
                  raw))))))))))

(cl-defmethod gui-backend-get-selection (selection-symbol target-type
                                          &context (window-system neo)
                                          &optional _time-stamp _terminal)
  "Call the native Neomacs selection backend."
  (neo--gui-backend-get-selection selection-symbol target-type _time-stamp _terminal))

;; Neomacs's X11 backend reports the GNU-compatible window system `x'
;; so clients such as EXWM can identify its frames, but its selection host
;; is still the native Neomacs selection service rather than GNU's
;; xselect.c stub path.
(cl-defmethod gui-backend-get-selection (selection-symbol target-type
                                          &context (window-system x)
                                          &optional _time-stamp _terminal)
  "Call the native Neomacs selection backend."
  (neo--gui-backend-get-selection selection-symbol target-type _time-stamp _terminal))

(defun neo--gui-backend-selection-exists-p (selection)
  "Return non-nil if SELECTION has an owner or offer on the Neomacs display."
  (if (and (eq system-type 'windows-nt)
           (fboundp 'w32-selection-exists-p))
      (w32-selection-exists-p selection)
    (let* ((selection (or selection 'PRIMARY))
           (owner-available (fboundp 'neomacs-selection-owner))
           (owner (and owner-available (neomacs-selection-owner selection))))
      (cond
       ((not owner-available)
        (or (and (assq selection neo--local-selection-alist) t)
            (when (fboundp 'neomacs-selection-exists-p)
              (and (neomacs-selection-exists-p selection) t))))
       ((memq owner '(this-process other-process)) t)
       ((eq owner 'none) nil)
       ((eq owner 'unknown)
        (when (fboundp 'neomacs-selection-exists-p)
          (and (neomacs-selection-exists-p selection) t)))
       (t
        (or (and (assq selection neo--local-selection-alist) t)
            (when (fboundp 'neomacs-selection-exists-p)
              (and (neomacs-selection-exists-p selection) t))))))))

(cl-defmethod gui-backend-selection-exists-p (selection
                                              &context (window-system neo))
  "Call the native Neomacs selection backend."
  (neo--gui-backend-selection-exists-p selection))

;; Neomacs's X11 backend reports the GNU-compatible window system `x'
;; so clients such as EXWM can identify its frames, but its selection host
;; is still the native Neomacs selection service rather than GNU's
;; xselect.c stub path.
(cl-defmethod gui-backend-selection-exists-p (selection
                                              &context (window-system x))
  "Call the native Neomacs selection backend."
  (neo--gui-backend-selection-exists-p selection))

(defcustom x-display-cursor-at-start-of-preedit-string nil
  "If non-nil, display the cursor at the start of any pre-edit text."
  :version "29.1"
  :type 'boolean
  :group 'neomacs)

(defvar x-preedit-overlay nil
  "The overlay currently used to display preedit text from a compose sequence.")

(defun x-clear-preedit-text ()
  "Clear the pre-edit overlay and remove itself from `pre-command-hook'."
  (when x-preedit-overlay
    (delete-overlay x-preedit-overlay)
    (setq x-preedit-overlay nil))
  (remove-hook 'pre-command-hook #'x-clear-preedit-text))

(defun x-preedit-text (event)
  "Display preedit text from a compose sequence in EVENT."
  (interactive "e")
  (when x-preedit-overlay
    (delete-overlay x-preedit-overlay)
    (setq x-preedit-overlay nil)
    (remove-hook 'pre-command-hook #'x-clear-preedit-text))
  (when (nth 1 event)
    (let ((string (propertize (nth 1 event) 'face '(:underline t))))
      (setq x-preedit-overlay (make-overlay (point) (point)))
      (add-hook 'pre-command-hook #'x-clear-preedit-text)
      (overlay-put x-preedit-overlay 'window (selected-window))
      (overlay-put x-preedit-overlay 'before-string
                   (if x-display-cursor-at-start-of-preedit-string
                       (propertize string 'cursor t)
                     string)))))

(defun x-device-class (name)
  "Return the device class of NAME.
Users should not call this function; see `device-class' instead."
  (and name
       (let ((downcased-name (downcase name)))
         (cond
          ((string-match-p "XTEST" name) 'test)
          ((string= "Virtual core pointer" name) 'core-pointer)
          ((string= "Virtual core keyboard" name) 'core-keyboard)
          ((string-match-p "eraser" downcased-name) 'eraser)
          ((string-match-p " pad" downcased-name) 'pad)
          ((or (string-match-p "wacom" downcased-name)
               (string-match-p "pen" downcased-name)
               (string-match-p "stylus" downcased-name))
           'pen)
          ((or (string-prefix-p "xwayland-touch:" name)
               (string-match-p "touchscreen" downcased-name))
           'touchscreen)
          ((or (string-match-p "trackpoint" downcased-name)
               (string-match-p "stick" downcased-name))
           'trackpoint)
          ((or (string-match-p "mouse" downcased-name)
               (string-match-p "optical" downcased-name)
               (string-match-p "pointer" downcased-name))
           'mouse)
          ((string-match-p "cursor" downcased-name) 'puck)
          ((or (string-match-p "keyboard" downcased-name)
               (string= name "USB USB Keykoard"))
           'keyboard)
          ((string-match-p "button" downcased-name) 'power-button)
          ((string-match-p "touchpad" downcased-name) 'touchpad)
          ((or (string-match-p "midi" downcased-name)
               (string-match-p "piano" downcased-name))
           'piano)
          ((or (string-match-p "wskbd" downcased-name)
               (and (string-match-p "/dev" downcased-name)
                    (string-match-p "kbd" downcased-name)))
           'keyboard)))))

;; The value-less form, which is what GNU writes here: `term/x-win.el:1634'
;; is `(defvar x-input-coding-function)', because the variable itself is
;; `src/xterm.c:32993' `DEFVAR_LISP' and this file only silences the compiler
;; before `setq'ing it below (GNU does the same at `term/x-win.el:1654').  A
;; `defvar' WITH a docstring is not a no-op:
;; `internal--define-uninitialized-variable' installs the docstring
;; unconditionally (`src/eval.c:909-912'), so the copy that used to sit here --
;; "Function used to determine the coding system for input method text." --
;; replaced GNU's C text ("Function used to determine the coding system used by
;; input methods.") the moment a GUI frame opened, and replaced the integer
;; `variable-documentation' the snarf installs with a string, which is exactly
;; what `lisp/help-fns.el:531-538' reads to decide a variable is defined in C.
;; Same defect as the `x-display-name' one ledger 179 deleted at :70, 296 lines
;; further down the same file.  DIVERGENCES.md 189.
(defvar x-input-coding-function)

(defun x-get-input-coding-system (x-locale)
  "Return a coding system for the locale X-LOCALE.
Return a coding system able to decode text sent with the input
method locale X-LOCALE, or nil if no coding system was found."
  (if (equal x-locale "C")
      'ascii
    (let ((locale (locale-translate (downcase x-locale))))
      (or (locale-name-match locale locale-preferred-coding-systems)
          (when locale
            (if (string-match "\\.\\([^@]+\\)" locale)
                (locale-charset-to-coding-system
                 (match-string 1 locale))))
          (let ((language-name
                 (locale-name-match locale locale-language-names)))
            (and (consp language-name) (cdr language-name)))))))

(setq x-input-coding-function #'x-get-input-coding-system)

(define-key special-event-map [preedit-text] #'x-preedit-text)

;; Drag-and-drop file handling
(require 'dnd)

(defun neomacs-drag-n-drop (event)
  "Handle a drag-n-drop EVENT by opening dropped files.
Files are opened via the standard `dnd-protocol-alist' handlers."
  (interactive "e")
  (let* ((window (posn-window (event-start event)))
         (urls (car (cdr (cdr event)))))
    (cond ((window-live-p window)
           (select-window window))
          ((frame-live-p window)
           (select-frame window)))
    (raise-frame)
    (setq window (selected-window))
    (when (listp urls)
      (dnd-handle-multiple-urls window urls 'private)
      (when (window-live-p window)
        (set-buffer (window-buffer window))))))

(define-key special-event-map [drag-n-drop] #'neomacs-drag-n-drop)

;; Frame opacity
(defun neomacs-set-frame-opacity (opacity &optional frame)
  "Set FRAME's background opacity to OPACITY (0.0 fully transparent, 1.0 opaque).
OPACITY can be a float (0.0-1.0) or an integer (0-100).
If FRAME is nil, use the selected frame.
This sets the `alpha-background' frame parameter, which makes the
background transparent while keeping text fully opaque."
  (interactive "nOpacity (0.0-1.0 or 0-100): ")
  (let ((f (or frame (selected-frame))))
    (set-frame-parameter f 'alpha-background opacity)))

;; Menu bar keyboard access (F10)
(defun neomacs-menu-bar-open (&optional frame initial-x)
  "Open the Neomacs menu bar.
This follows the X/PGTK backend shape: when the frame has a menu bar,
the backend menu accelerator is used if present; otherwise fall back to
`popup-menu' so Lisp still drives command lookup and execution."
  (interactive "i")
  (cond
   ((and (not (zerop (or (frame-parameter frame 'menu-bar-lines) 0)))
         (fboundp 'accelerate-menu))
    (accelerate-menu frame))
   (t
    (force-mode-line-update)
    (redisplay)
    (let* ((x (max (or initial-x 0) tty-menu--initial-menu-x))
           (menu (menu-bar-menu-at-x-y x 0 frame)))
      (popup-menu (or
                   (lookup-key-ignore-too-long
                    global-map (vector 'menu-bar menu))
                   (lookup-key-ignore-too-long
                    (current-local-map) (vector 'menu-bar menu))
                   (cdar (minor-mode-key-binding (vector 'menu-bar menu)))
                   (mouse-menu-bar-map))
                  (posn-at-x-y x 0 frame t) nil t)))))

;;; Scroll indicators

(declare-function neomacs-set-scroll-indicators "neomacsterm.c" (enabled))

(define-minor-mode neomacs-scroll-indicator-mode
  "Toggle scroll position indicators and active window focus ring."
  :global t
  :group 'frames
  :init-value nil
  (neomacs-set-scroll-indicators neomacs-scroll-indicator-mode))

;;; Desktop notifications

(defun neomacs-notify (title body &optional urgency)
  "Show a desktop notification with TITLE and BODY.
URGENCY is one of `low', `normal' (default), or `critical'."
  (interactive "sTitle: \nsBody: ")
  (require 'notifications)
  (notifications-notify
   :title title
   :body body
   :app-name "Neomacs"
   :urgency (or urgency 'normal)))

;;; Borderless mode toggle

(defun neomacs-toggle-decorations (&optional frame)
  "Toggle between decorated and borderless window mode.
Borderless mode only removes the native window decorations, as GNU Emacs
does for the `undecorated' frame parameter.  Buffer text starts at the top
of the frame."
  (interactive)
  (let* ((f (or frame (selected-frame)))
         (currently-undecorated (frame-parameter f 'undecorated)))
    (set-frame-parameter f 'undecorated (not currently-undecorated))))

;;; GPU Toolbar

(defcustom neomacs-toolbar-icon-theme 'vscode-like
  "Icon theme used for GPU tool-bar image lookup.
The value `gnu' keeps GNU Emacs image lookup unchanged.  Other values
replace recognized GNU tool-bar image names with SVG files from
\"etc/toolbar-icons\" and fall back to GNU images when no themed icon exists."
  :type '(choice (const :tag "GNU Emacs images" gnu)
                 (const :tag "Neomacs" neomacs)
                 (const :tag "VS Code-like" vscode-like)
                 (const :tag "JetBrains-like" jetbrains-like)
                 (const :tag "Atom-like" atom-like)
                 (const :tag "Material" material))
  :group 'frames)

(defcustom neomacs-toolbar-icon-directory nil
  "Directory containing user-provided SVG tool-bar icons.
When non-nil, this directory is checked before `neomacs-toolbar-icon-theme'.
Files should use GNU tool-bar image base names, for example \"save.svg\" or
\"mail/compose.svg\"."
  :type '(choice (const :tag "Use selected theme" nil)
                 directory)
  :group 'frames)

;;; Extra spacing (line-height and letter-spacing)

(declare-function neomacs-set-extra-spacing "neomacsterm.c"
  (line-spacing letter-spacing))

(defcustom neomacs-extra-line-spacing 0
  "Extra vertical spacing between text rows in pixels.
Applied at the render level on top of Emacs line-spacing."
  :type 'integer
  :group 'frames
  :set (lambda (sym val)
         (set-default sym val)
         (neomacs-set-extra-spacing
          val (if (boundp 'neomacs-extra-letter-spacing)
                  neomacs-extra-letter-spacing 0))))

(defcustom neomacs-extra-letter-spacing 0
  "Extra horizontal spacing between characters in pixels.
Applied at the render level."
  :type 'integer
  :group 'frames
  :set (lambda (sym val)
         (set-default sym val)
         (neomacs-set-extra-spacing
          (if (boundp 'neomacs-extra-line-spacing)
              neomacs-extra-line-spacing 0)
          val)))

;;; Background gradient

;; The effect profile is no longer a single opaque option.  Every property is
;; its own `defcustom' in neomacs-effects.el, generated for the decorative
;; effects and written by hand for the ones people tune, so customization is
;; discoverable and typed rather than a list of sexps.  There is no public
;; setter: `neomacs--effect-set' exists only to mirror GNU options such as
;; `blink-cursor-mode' into the renderer, and for buffer-local cursor profiles.

(defvar-local neomacs-cursor-effect nil
  "Per-buffer cursor effect profile.
The value is one entry or a list of entries in the effect/plist format.
Only cursor effects are used when rendering this buffer's cursor.")

;;; Display / cursor debug state dump (issue #855)

(defconst neomacs--display-debug-capture-timeout 2.0
  "Seconds `neomacs-dump-display-state' waits for fresh cursor geometry.")

(defun neomacs--display-debug-bundle ()
  "Return the live display debug bundle as a JSON alist.
Reading it also arms in-process `neomacs::cursor_geometry' capture."
  (json-parse-string (neomacs--frame-snapshot nil 'display-debug)
                     :object-type 'alist :array-type 'array
                     :null-object :null :false-object :false))

(defun neomacs--display-debug-new-stages (before after)
  "Return the geometry stages logged in AFTER that BEFORE did not have.
BEFORE and AFTER are bundles from `neomacs--display-debug-bundle'.  The
result is a list of the symbols `layout' and `draw'."
  (let ((old (append (alist-get 'cursor_geometry_log before) nil))
        stages)
    (dolist (line (append (alist-get 'cursor_geometry_log after) nil))
      (unless (member line old)
        (when (and (string-match-p " stage=layout " line) (not (memq 'layout stages)))
          (push 'layout stages))
        (when (and (string-match-p " stage=draw " line) (not (memq 'draw stages)))
          (push 'draw stages))))
    stages))

(defun neomacs-dump-display-state (&optional path)
  "Write a JSON debug bundle of live Neomacs display state to PATH.
The bundle holds the render thread's last-presented state (presentation
id, frame sequence, retained-static vs. full-render path, scale/surface
size, cursor blink/visibility/inverse-video, animation override, and
input-scroll offset) and the frame snapshot, both captured BEFORE any
redisplay, so a stale frame is recorded as it was.

It then arms in-process `neomacs::cursor_geometry' capture, forces one
redisplay, and waits up to `neomacs--display-debug-capture-timeout'
seconds for a fresh `stage=layout' and `stage=draw' pair.  So, unlike
earlier versions, the command may repaint the frame; the pre-redisplay
state above is what a repaint could change.  The bundle's
`cursor_geometry_log' holds those lines (with any earlier ones, when
`RUST_LOG' pre-armed the target), and `post_redisplay_last_presented'
the render state after that redisplay.  If the pair does not arrive in
time, the bundle is still written and `cursor_geometry_capture_error'
says which stage was missing; otherwise that field is null.  No
environment variable is needed.  Capture stays armed afterwards in a
bounded 64-line ring, so later dumps also carry multi-frame history.

The JSON bundle includes visible buffer text in `frame_snapshot.text';
review and remove any private content before sharing it publicly.

When called interactively without a prefix argument, or via
`Help -> Dump Display Debug State', writes immediately without opening the
minibuffer so the active window and cursor state are captured undisturbed.
With a prefix argument (`C-u'), prompts for the destination file.

When PATH is nil, uses `$NEOMACS_DEBUG_DISPLAY_DUMP' if set (treating an
existing directory as a target folder), or otherwise creates a timestamped
file in `temporary-file-directory'.  Returns the written file path."
  (interactive (list (when current-prefix-arg
                       (read-file-name "Write display debug state to: "))))
  (let* ((env-path (getenv "NEOMACS_DEBUG_DISPLAY_DUMP"))
         (default-name (format "neomacs-display-debug-%d-%d.json"
                               (emacs-pid)
                               (floor (float-time))))
         (target
          (cond
           ((and (stringp path) (not (string-empty-p path)))
            (if (file-directory-p path)
                (expand-file-name default-name path)
              (expand-file-name path)))
           ((and (stringp env-path) (not (string-empty-p env-path)))
            (if (file-directory-p env-path)
                (expand-file-name default-name env-path)
              (expand-file-name env-path)))
           (t
            (expand-file-name default-name temporary-file-directory))))
         ;; The unhealed state first: no redisplay has run yet.
         (before (neomacs--display-debug-bundle))
         (started (float-time))
         (deadline (+ started neomacs--display-debug-capture-timeout))
         after stages)
    (force-window-update)
    (while (progn
             (redisplay t)
             (setq after (neomacs--display-debug-bundle)
                   stages (neomacs--display-debug-new-stages before after))
             (and (not (and (memq 'layout stages) (memq 'draw stages)))
                  (< (float-time) deadline)))
      (sit-for 0.05))
    (let ((bundle (copy-sequence before))
          (missing (delq nil (list (unless (memq 'layout stages) "stage=layout")
                                   (unless (memq 'draw stages) "stage=draw")))))
      (setf (alist-get 'cursor_geometry_log bundle)
            (alist-get 'cursor_geometry_log after))
      (setf (alist-get 'cursor_geometry_capture_enabled bundle)
            (alist-get 'cursor_geometry_capture_enabled after))
      (setf (alist-get 'post_redisplay_last_presented bundle)
            (alist-get 'last_presented after))
      (setf (alist-get 'cursor_geometry_capture_error bundle)
            (if missing
                (format "no fresh %s line within %.1f s of a forced redisplay"
                        (string-join missing " or ")
                        neomacs--display-debug-capture-timeout)
              :null))
      (setf (alist-get 'cursor_geometry_capture_wait_ms bundle)
            (round (* 1000 (- (float-time) started))))
      (let ((coding-system-for-write 'no-conversion))
        (with-temp-file target
          (set-buffer-multibyte nil)
          (insert (json-serialize bundle :null-object :null :false-object :false))))
      (message
       (if missing
           "Wrote display debug state to %s (forced a repaint; cursor geometry incomplete: %s; see cursor_geometry_capture_error)"
         "Wrote display debug state to %s (forced a repaint for fresh cursor geometry; capture stays armed, 64-line ring)")
       target (string-join missing ", ")))
    target))

(when (boundp 'menu-bar-help-menu)
  (define-key-after menu-bar-help-menu [neomacs-dump-display-state]
    '(menu-item "Dump Display Debug State" neomacs-dump-display-state
                :help "Write live display and cursor debug snapshot to a JSON file")
    'send-emacs-bug-report))

;; Provide the feature
;; The customization surface: one option per property for the slots people
;; tune, one per effect for the decorative gallery.  Loaded here so the options
;; exist as soon as the display does, which is what lets `custom-file' restore
;; them without an explicit `require'.
(require 'neomacs-effects nil t)

(provide 'neo-win)
(provide 'term/neo-win)

;;; neo-win.el ends here
