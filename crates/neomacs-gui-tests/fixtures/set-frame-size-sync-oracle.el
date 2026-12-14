;;; set-frame-size-sync-oracle.el --- Attested GUI oracle for synchronous frame-size geometry -*- lexical-binding: t -*-

;; GNU Emacs 31.1 (`src/frame.c:4621-4642, 929-999, 4135-4148, 5815-6033`,
;; `src/xterm.c:28432-28468, 28565-28593`, `src/gtkutil.c:1262-1275`)
;; synchronously waits up to `x-wait-for-event-timeout' for ConfigureNotify and
;; runs `do_pending_window_change(false)' before frame-size mutators return on
;; a visible X11 frame. When `x-wait-for-event-timeout' is nil, `x_wait_for_event'
;; returns immediately and queries observe committed OLD geometry.

;; This row measures the settled geometry of the synchronous resize, not how
;; fast the X server can deliver the ConfigureNotify. The 0.1 s default is a
;; latency race under load (a slow retire then leaves the snapshot at the OLD
;; size on either leg); both GNU's `x_wait_for_event' and Neomacs's
;; evidence-based retire honor this variable, so bound the wait generously.
(setq x-wait-for-event-timeout 2.0)

(defun neo-sfs-snap (prefix tag)
  (format "%s %s fw=%d fh=%d pw=%d ph=%d fpx=%d fpy=%d ftw=%d fth=%d wbw=%d wtw=%d wbh=%d wth=%d"
          prefix
          tag
          (frame-width)
          (frame-height)
          (frame-parameter nil 'width)
          (frame-parameter nil 'height)
          (frame-pixel-width)
          (frame-pixel-height)
          (frame-text-width)
          (frame-text-height)
          (window-body-width)
          (window-total-width)
          (window-body-height)
          (window-total-height)))

(defvar neo-sfs-lines nil)

;; Every frame-size mutator is timed and recorded as an SFS-TIMING line: the
;; row compares geometry, not these numbers, but a host that waits out the
;; bound on a call that needs no ConfigureNotify shows up here.
(defmacro neo-sfs-timed (tag &rest body)
  `(let ((started (float-time)))
     ,@body
     (push (format "SFS-TIMING %s %.6f" ,tag (- (float-time) started))
           neo-sfs-lines)))

;; 1. Top-level startup path (exact sequence from issue-913-ellipsis-cursor.el):
;; no redisplay, no sit-for, no idle timer before inspecting geometry.
(scroll-bar-mode -1)
(neo-sfs-timed "top-80x24" (set-frame-size (selected-frame) 80 24))
(push (neo-sfs-snap "SFS-TOP" "top-after-sfs-80x24") neo-sfs-lines)

(neo-sfs-timed "top-80x24-repeat" (set-frame-size (selected-frame) 80 24))
(push (neo-sfs-snap "SFS-TOP" "top-after-sfs-80x24-repeat") neo-sfs-lines)

;; 2. Post-startup checks on a settled realized X11 frame (after openbox's
;;    initial reparent ConfigureNotify has completed):
;;    - explicit `set-frame-size' (zero-wait immediate query) + repeat
;;    - chrome implied resize: scroll-bar on/off (normal & inhibited), fringes, tab-bar
;;    - `modify-frame-parameters' explicit width/height
(run-with-idle-timer
 0.1 nil
 (lambda ()
   ;; Wait once for any initial WM reparent ConfigureNotify so GNU's
   ;; `x_wait_for_event' cannot be woken early by the initial frame map.
   (sit-for 0.05)

   (neo-sfs-timed "idle-80x24" (set-frame-size (selected-frame) 80 24))
   (push (neo-sfs-snap "SFS-SYNC" "idle-after-sfs-80x24") neo-sfs-lines)

   ;; Same size again: a no-op that GNU returns from before the toolkit.
   (neo-sfs-timed "idle-80x24-repeat" (set-frame-size (selected-frame) 80 24))
   (push (neo-sfs-snap "SFS-SYNC" "idle-after-sfs-80x24-repeat") neo-sfs-lines)

   (neo-sfs-timed "idle-60x20" (set-frame-size (selected-frame) 60 20))
   (push (neo-sfs-snap "SFS-SYNC" "idle-after-sfs-60x20") neo-sfs-lines)

   ;; Uninhibited scroll-bar toggle preserves text width (60 cols) and changes fpx.
   ;; GTK3 defers `gtk_window_resize' on scroll-bar/fringe toggles to its next
   ;; main-loop tick under a window manager, so yield once for GTK3 to settle.
   (neo-sfs-timed "scroll-bar-on" (scroll-bar-mode 1))
   (sit-for 0.05)
   (push (neo-sfs-snap "SFS-SYNC" "idle-scroll-bar-on") neo-sfs-lines)
   (neo-sfs-timed "scroll-bar-off" (scroll-bar-mode -1))
   (sit-for 0.05)
   (push (neo-sfs-snap "SFS-SYNC" "idle-scroll-bar-off") neo-sfs-lines)

   ;; Inhibited scroll-bar toggle preserves fpx and shrinks text width immediately.
   (let ((frame-inhibit-implied-resize t))
     (neo-sfs-timed "scroll-bar-on-inhibited" (scroll-bar-mode 1))
     (push (neo-sfs-snap "SFS-SYNC" "idle-scroll-bar-on-inhibited") neo-sfs-lines)
     (neo-sfs-timed "scroll-bar-off-inhibited" (scroll-bar-mode -1))
     (push (neo-sfs-snap "SFS-SYNC" "idle-scroll-bar-off-inhibited") neo-sfs-lines))

   ;; Uninhibited fringe change preserves text width and changes fpx.
   (neo-sfs-timed "fringes-0"
     (modify-frame-parameters (selected-frame) '((left-fringe . 0) (right-fringe . 0))))
   (sit-for 0.05)
   (push (neo-sfs-snap "SFS-SYNC" "idle-fringes-0") neo-sfs-lines)
   (neo-sfs-timed "fringes-8"
     (modify-frame-parameters (selected-frame) '((left-fringe . 8) (right-fringe . 8))))
   (sit-for 0.05)
   (push (neo-sfs-snap "SFS-SYNC" "idle-fringes-8") neo-sfs-lines)

   ;; `tab-bar-mode' is inhibited by default `frame-inhibit-implied-resize' = (tab-bar-lines).
   (neo-sfs-timed "tab-bar-on" (tab-bar-mode 1))
   (push (neo-sfs-snap "SFS-SYNC" "idle-tab-bar-on") neo-sfs-lines)
   (neo-sfs-timed "tab-bar-off" (tab-bar-mode -1))
   (push (neo-sfs-snap "SFS-SYNC" "idle-tab-bar-off") neo-sfs-lines)

   ;; `modify-frame-parameters' explicit width/height settles to 72x25.
   (neo-sfs-timed "mfp-72x25"
     (modify-frame-parameters (selected-frame) '((width . 72) (height . 25))))
   (sit-for 0.05)
   (push (neo-sfs-snap "SFS-SYNC" "idle-mfp-72x25") neo-sfs-lines)

   (let ((out (or (getenv "NEOMACS_SFS_SYNC_RESULT_FILE")
                  (error "NEOMACS_SFS_SYNC_RESULT_FILE not set"))))
     (with-temp-file out
       (dolist (line (nreverse neo-sfs-lines))
         (insert line "\n"))
       (insert "SFS-SYNC-PASS\n")))
   (kill-emacs 0)))
