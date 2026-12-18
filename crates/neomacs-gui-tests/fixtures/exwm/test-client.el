;;; test-client.el --- minimal controllable X11 client for EXWM tests  -*- lexical-binding: t; -*-

;;; Commentary:

;; A tiny top-level X11 client used to drive EXWM management tests.  It is a
;; separate X client (its own XELB connection), so a window manager sees it
;; exactly as it sees any foreign application:
;;
;;   nested-x.sh run neomacs --batch -Q -l crates/neomacs-gui-tests/fixtures/exwm/test-client.el -- \
;;       --name neomacs-test --class NeomacsTest --title "Neomacs Test" \
;;       --geometry 400x300+10+10 --seconds 30
;;
;; It prints `TEST-CLIENT: window 0xNNN' on stdout once mapped, then stays alive
;; for --seconds (or until it receives WM_DELETE_WINDOW / DestroyNotify).  A
;; supervising script can read the window id and then drive EXWM.

;;; Code:

(let ((dir (file-name-directory (or load-file-name buffer-file-name))))
  (load (expand-file-name "exwm-harness-lib" dir)))

(exwm-harness-load-path)
(require 'xcb)

(defun exwm-test-client--arg (args flag default)
  "Return the value of FLAG in ARGS, or DEFAULT."
  (let ((tail args) (value default) (done nil))
    (while (and tail (not done))
      (if (equal (car tail) flag)
          (setq value (cadr tail) done t)
        (setq tail (cdr tail))))
    value))

(defun exwm-test-client--flagp (args flag)
  "Return non-nil when boolean FLAG is present in ARGS."
  (member flag args))

(defun exwm-test-client--geometry (spec)
  "Parse \"WxH+X+Y\" SPEC into a plist, defaulting missing fields."
  (if (and spec (string-match
                 "\\`\\([0-9]+\\)x\\([0-9]+\\)\\(?:\\([+-][0-9]+\\)\\([+-][0-9]+\\)\\)?\\'"
                 spec))
      (list :width (string-to-number (match-string 1 spec))
            :height (string-to-number (match-string 2 spec))
            :x (if (match-string 3 spec) (string-to-number (match-string 3 spec)) 10)
            :y (if (match-string 4 spec) (string-to-number (match-string 4 spec)) 10))
    (list :width 400 :height 300 :x 10 :y 10)))

(defun exwm-test-client--set-property (conn window atom type string)
  "Set STRING as an 8-bit property ATOM of TYPE on WINDOW."
  (xcb:+request conn
    (make-instance 'xcb:ChangeProperty
                   :mode xcb:PropMode:Replace
                   :window window
                   :property atom
                   :type type
                   :format 8
                   :data-len (length string)
                   :data string)))

(defun exwm-test-client--set-atom-prop (conn window property type atoms)
  "Set 32-bit ATOM list ATOMS as PROPERTY of TYPE on WINDOW."
  (let ((data (apply #'vconcat (mapcar #'xcb:-pack-u4-lsb atoms))))
    (xcb:+request conn
      (make-instance 'xcb:ChangeProperty
                     :mode xcb:PropMode:Replace
                     :window window
                     :property property
                     :type type
                     :format 32
                     :data-len (length atoms)
                     :data data))))

(let* ((args command-line-args-left)
       ;; Strip a leading `--' so callers can use `--' as a separator.
       (args (if (and args (equal (car args) "--")) (cdr args) args))
       (name (exwm-test-client--arg args "--name" "neomacs-test-client"))
       (class-name (exwm-test-client--arg args "--class" "NeomacsTestClient"))
       (title (exwm-test-client--arg args "--title" name))
       (seconds (string-to-number
                 (exwm-test-client--arg args "--seconds" "30")))
       (geometry (exwm-test-client--geometry
                  (exwm-test-client--arg args "--geometry" "400x300+10+10")))
       (conn (exwm-harness-connect))
       (root (exwm-harness-root-window conn))
       (window (xcb:generate-id conn))
       (string-atom (exwm-harness-intern-atom conn "STRING"))
       (atom-atom (exwm-harness-intern-atom conn "ATOM"))
       (wm-name (exwm-harness-intern-atom conn "WM_NAME"))
       (wm-class (exwm-harness-intern-atom conn "WM_CLASS"))
       (wm-protocols (exwm-harness-intern-atom conn "WM_PROTOCOLS"))
       (wm-delete (exwm-harness-intern-atom conn "WM_DELETE_WINDOW"))
       (mapped nil)
       (closed nil)
       (result 0))

  ;; WM_CLASS is two NUL-terminated strings: instance and class.
  (let ((wm-class-value (concat name "\0" class-name "\0")))
    (unwind-protect
      (progn
        (xcb:+request conn
          (make-instance 'xcb:CreateWindow
                         :depth 0
                         :wid window
                         :parent root
                         :x (plist-get geometry :x)
                         :y (plist-get geometry :y)
                         :width (plist-get geometry :width)
                         :height (plist-get geometry :height)
                         :border-width 0
                         :class xcb:WindowClass:InputOutput
                         :visual 0
                         :value-mask xcb:CW:EventMask
                         :event-mask (logior xcb:EventMask:StructureNotify
                                             xcb:EventMask:PropertyChange
                                             xcb:EventMask:Exposure)))
        (exwm-test-client--set-property conn window wm-name string-atom title)
        (exwm-test-client--set-property conn window wm-class string-atom wm-class-value)
        (exwm-test-client--set-atom-prop conn window wm-protocols atom-atom
                                         (list wm-delete))
        ;; Register listeners before MapWindow so readiness is event-driven.
        (xcb:+event conn 'xcb:MapNotify
                    (lambda (data _synthetic)
                      (let ((event (xcb:unmarshal-new 'xcb:MapNotify data)))
                        (when (= (slot-value event 'window) window)
                          (setq mapped t)))))
        (xcb:+event conn 'xcb:DestroyNotify
                    (lambda (data _synthetic)
                      (let ((event (xcb:unmarshal-new 'xcb:DestroyNotify data)))
                        (when (= (slot-value event 'window) window)
                          (setq closed t)))))
        (xcb:+event conn 'xcb:ClientMessage
                    (lambda (data _synthetic)
                      (let* ((msg (ignore-errors
                                      (xcb:unmarshal-new 'xcb:ClientMessage
                                                         data)))
                             (d32 (and msg
                                       (ignore-errors
                                         (slot-value
                                          (slot-value msg 'data) 'data32)))))
                        (when (and msg
                                   (= (or (slot-value msg 'format) 0) 32)
                                   (eql (slot-value msg 'window) window)
                                   (= (slot-value msg 'type) wm-protocols)
                                   d32 (> (length d32) 0)
                                   (= (elt d32 0) wm-delete))
                          (setq closed t)))))
        (xcb:+request conn
          (make-instance 'xcb:MapWindow :window window))
        ;; A background pixel makes the window visibly distinct on Xephyr.
        (xcb:+request conn
          (make-instance 'xcb:ChangeWindowAttributes
                         :window window
                         :value-mask xcb:CW:BackPixel
                         :background-pixel #x336699))
        (xcb:flush conn)

        (let ((process (slot-value conn 'process))
              (map-deadline (+ (float-time) 10)))
          ;; Wait for MapNotify before advertising readiness.  Under EXWM the
          ;; initial MapWindow is redirected into a MapRequest; on a bare
          ;; server it maps immediately.  `xcb:flush' alone does not mean the
          ;; window is mapped yet.
          (while (and (process-live-p process)
                      (not mapped)
                      (< (float-time) map-deadline))
            (accept-process-output process 0.1))
          (if (not mapped)
              (progn
                (setq result 1)
                (princ (format "TEST-CLIENT: map timeout 0x%x\n" window))
                (terpri)
                (flush-standard-output))
            (progn
              (princ (format "TEST-CLIENT: window 0x%x name=%s class=%s\n"
                             window name class-name))
              (terpri)
              (flush-standard-output)
              ;; Run the XELB event loop for up to SECONDS or until the
              ;; window is destroyed or receives WM_DELETE_WINDOW.
              (let ((deadline (+ (float-time) seconds)))
                (while (and (process-live-p process)
                            (not closed)
                            (< (float-time) deadline))
                  (accept-process-output process 0.1)))
              (princ (format "TEST-CLIENT: exiting 0x%x\n" window))
              (flush-standard-output)))))
      (ignore-errors
        (xcb:+request conn
          (make-instance 'xcb:UnmapWindow :window window))
        (xcb:flush conn))
      (xcb:disconnect conn))
  (kill-emacs result)))

;;; test-client.el ends here
