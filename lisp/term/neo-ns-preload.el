;;; neo-ns-preload.el --- dump-safe macOS defaults  -*- lexical-binding: t -*-

;; Copyright (C) 2026 Free Software Foundation, Inc.

;; This file is part of GNU Emacs.

;;; Commentary:

;; GNU's macOS build preloads `term/ns-win' (lisp/loadup.el:347-356), so its
;; face, key bindings and `mac-*' variable aliases exist in batch and TTY
;; sessions and before the user's init file runs.  Neomacs is not an NS build
;; and `ns-win' refuses to load without the `ns' feature, so the parts that do
;; not depend on the NS window system are ported here.  `loadup' loads this
;; file at the position where GNU loads `ns-win'; the position decides the
;; face IDs of every face defined later.
;;
;; `term/neo-preload' holds the Cmd (`super') bindings and the file-panel
;; commands.
;;
;; Not ported from `ns-win' because Neomacs implements them differently or
;; not at all: the `drag-n-drop' bindings, the services that Emacs offers to
;; other applications, and `frame-title-format'.

;;; Code:

(defgroup ns nil
  "GNUstep/macOS specific features."
  :group 'environment)

;; GNU ns-win.el:297-300.
(defface ns-working-text-face
  '((t :underline t))
  "Face used to highlight working text during compose sequence insert."
  :group 'ns)

;;;; Key bindings (GNU ns-win.el:160-169, 195-203).

(define-key global-map [home] 'beginning-of-buffer)
(define-key global-map [end] 'end-of-buffer)
(define-key global-map [kp-home] 'beginning-of-buffer)
(define-key global-map [kp-end] 'end-of-buffer)
(define-key global-map [kp-prior] 'scroll-down-command)
(define-key global-map [kp-next] 'scroll-up-command)

;; Allow shift-clicks to work similarly to under Nextstep.
(define-key global-map [S-mouse-1] 'mouse-save-then-kill)
(global-unset-key [S-down-mouse-1])

;;;; Scroll bars (GNU ns-win.el:719-724).
;; A Cocoa scroll bar sends its events when the button goes down.

(global-set-key [vertical-scroll-bar down-mouse-1] 'scroll-bar-toolkit-scroll)
(global-set-key [horizontal-scroll-bar down-mouse-1] 'scroll-bar-toolkit-horizontal-scroll)
(global-unset-key [vertical-scroll-bar mouse-1])
(global-unset-key [vertical-scroll-bar drag-mouse-1])
(global-unset-key [horizontal-scroll-bar mouse-1])
(global-unset-key [horizontal-scroll-bar drag-mouse-1])

;;;; More key bindings.

(make-non-key-event 'ns-open-temp-file)
(make-non-key-event 'ns-new-frame)
(make-non-key-event 'ns-show-prefs)
(define-key global-map [ns-open-temp-file] [ns-open-file])
(define-key global-map [ns-new-frame] 'make-frame)
(define-key global-map [ns-show-prefs] 'customize)

(defun ns-next-frame ()
  "Switch to next visible frame."
  (interactive)
  (other-frame 1))

;;;; New frames (GNU ns-win.el:602-605).

;; macOS gives a new frame the keyboard, so select it.  Otherwise
;; `delete-frame' does not know that it deletes the frame with the keyboard.
(add-hook 'after-make-frame-functions 'select-frame)

;;;; Services (GNU ns-win.el:220-258).

(declare-function ns-perform-service "nsfns.m" (service send))

(defun ns-define-service (path)
  (let ((mapping [menu-bar services])
	(service (mapconcat 'identity path "/"))
	(name (intern
               (subst-char-in-string
                ?\s ?-
                (mapconcat 'identity (cons "ns-service" path) "-")))))
    ;; This defines the function.
    (defalias name
      (lambda (arg)
        (interactive "p")
        (let* ((in-string
                (cond ((stringp arg) arg)
                      (mark-active
                       (buffer-substring (region-beginning) (region-end)))))
               (out-string (ns-perform-service service in-string)))
          (cond
           ((stringp arg) out-string)
           ((and out-string (or (not in-string)
                                (not (string= in-string out-string))))
            (if mark-active (delete-region (region-beginning) (region-end)))
            (insert out-string)
            (setq deactivate-mark nil))))))
    (cond
     ((lookup-key global-map mapping)
      (while (cdr path)
	(setq mapping (vconcat mapping (list (intern (car path)))))
	(if (not (keymapp (lookup-key global-map mapping)))
	    (define-key global-map mapping
	      (cons (car path) (make-sparse-keymap (car path)))))
	(setq path (cdr path)))
      (setq mapping (vconcat mapping (list (intern (car path)))))
      (define-key global-map mapping (cons (car path) name))))
    name))

;;;; Carbon port aliases (GNU ns-win.el:208-218, 560-568).

;; `term/neo-win' repeats the aliases at GUI startup, when it also ships the
;; modifier policy to the display.
(defvaralias 'ns-option-modifier 'ns-alternate-modifier)
(defvaralias 'ns-right-option-modifier 'ns-right-alternate-modifier)
(defvaralias 'mac-allow-anti-aliasing 'ns-antialias-text)
(defvaralias 'mac-command-modifier 'ns-command-modifier)
(defvaralias 'mac-right-command-modifier 'ns-right-command-modifier)
(defvaralias 'mac-control-modifier 'ns-control-modifier)
(defvaralias 'mac-right-control-modifier 'ns-right-control-modifier)
(defvaralias 'mac-option-modifier 'ns-option-modifier)
(defvaralias 'mac-right-option-modifier 'ns-right-option-modifier)
(defvaralias 'mac-function-modifier 'ns-function-modifier)
(declare-function ns-do-applescript "nsfns.m" (script))
(defalias 'do-applescript 'ns-do-applescript)

;;;; Trackpad and mouse wheel scrolling (GNU ns-win.el:727-745).

(defvar mouse-wheel-progressive-speed)
;; GNU tests for macOS 10.7 or later, which Neomacs requires anyway.
(setq mouse-wheel-progressive-speed nil)
(put 'mouse-wheel-progressive-speed 'customized-value
     (list (custom-quote (symbol-value 'mouse-wheel-progressive-speed))))

;;;; File names in decomposed UTF-8 (GNU ns-win.el:378-383).

;; Used prior to Emacs 25.
(define-coding-system-alias 'utf-8-nfd 'utf-8-hfs)

(set-file-name-coding-system 'utf-8-hfs-unix)

(provide 'neo-ns-preload)

;;; neo-ns-preload.el ends here
