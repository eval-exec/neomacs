;;; set-frame-size-event-point-x11.el --- GNU ConfigureNotify event-point oracle -*- lexical-binding: t -*-

;; GNU Emacs 31.1 processes ConfigureNotify only inside XTread_socket
;; (src/xterm.c:21342, 21577-21590), reached from x_wait_for_event
;; (src/xterm.c:28432-28476; returns at once unless x-wait-for-event-timeout is
;; a float, :28434-28435) and gobble_input (src/keyboard.c:8072; sit-for calls
;; it before wait_reading_process_output, src/dispnew.c:7003).
;; Geometry readers are pure field readers (frame-native-width
;; src/frame.c:4381-4395, frame-text-width :4475-4481, frame-pixel-width
;; lisp/frame.el:1903 alias). With x-wait-for-event-timeout nil a visible
;; frame's set-frame-size sends the request and returns without reading X
;; events (xg_frame_set_char_size, src/gtkutil.c:1262-1275); the immediate
;; committed fields stay at the old geometry until an event point processes
;; the ConfigureNotify.
;;
;; GNU's frame-parameter 'width/'height (lisp/frame.el:1883-1900 ->
;; Fframe_parameters, src/frame.c:4135-4148) can transiently report the
;; pending new_size_p slots (new_height / FRAME_LINE_HEIGHT, new_width /
;; FRAME_COLUMN_WIDTH) once XTread_socket has run change_frame_size(delay=true)
;; (src/dispnew.c:6706-6713) but before do_pending_window_change applies it;
;; that window is timing-dependent, so the immediate snapshot pins frame-width
;; and frame-height read first plus the committed pixel/text/window readers,
;; and the frame-parameter values are pinned only on the settled snapshots.

(setq x-wait-for-event-timeout 2.0)

(defun neo-sfe-committed (tag)
  (format "SFE-IMMEDIATE %s fw=%d fh=%d fpx=%d fpy=%d fnw=%d fnh=%d ftw=%d fth=%d wbw=%d wtw=%d"
          tag
          (frame-width)
          (frame-height)
          (frame-pixel-width)
          (frame-pixel-height)
          (frame-native-width)
          (frame-native-height)
          (frame-text-width)
          (frame-text-height)
          (window-body-width)
          (window-total-width)))

(defun neo-sfe-snap (tag)
  (format "SFE-SETTLED %s fw=%d fh=%d pw=%s ph=%s fpx=%d fpy=%d fnw=%d fnh=%d ftw=%d fth=%d wbw=%d wtw=%d"
          tag
          (frame-width)
          (frame-height)
          (frame-parameter nil 'width)
          (frame-parameter nil 'height)
          (frame-pixel-width)
          (frame-pixel-height)
          (frame-native-width)
          (frame-native-height)
          (frame-text-width)
          (frame-text-height)
          (window-body-width)
          (window-total-width)))

(defvar neo-sfe-lines nil)

(scroll-bar-mode -1)

(run-with-idle-timer
 0.1 nil
 (lambda ()
   ;; Let the initial WM reparent ConfigureNotify settle first.
   (sit-for 0.05)
   (set-frame-size (selected-frame) 80 24)
   (push (neo-sfe-snap "settled-80x24") neo-sfe-lines)

   ;; timeout nil request 60x20: no x_wait_for_event read of the X events.
   (let ((x-wait-for-event-timeout nil))
     (set-frame-size (selected-frame) 60 20))
   (push (neo-sfe-committed "nil-sfs-60x20") neo-sfe-lines)

   ;; Event point (sit-for -> gobble_input -> XTread_socket): adopt the
   ;; queued ConfigureNotify. Bounded poll keeps the wait load-tolerant.
   (let ((deadline (+ (float-time) 2.0))
         (old (frame-pixel-width)))
     (while (and (= (frame-pixel-width) old) (< (float-time) deadline))
       (sit-for 0.01)))
   (push (neo-sfe-snap "after-event-point-60x20") neo-sfe-lines)

   (let ((out (or (getenv "NEOMACS_SFE_RESULT_FILE")
                  (error "NEOMACS_SFE_RESULT_FILE not set"))))
     (with-temp-file out
       (dolist (line (nreverse neo-sfe-lines))
         (insert line "\n"))
       (insert "SFE-PASS\n")))
   (kill-emacs 0)))
