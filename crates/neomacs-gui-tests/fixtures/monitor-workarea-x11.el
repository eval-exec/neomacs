;;; monitor-workarea-x11.el --- X11 EWMH workarea parity probe -*- lexical-binding: t; -*-

;; Exercises `frame-monitor-geometry', `frame-monitor-workarea', and
;; `display-monitor-attributes-list' across startup and live X11 EWMH
;; property transitions (`_NET_WORKAREA', `_NET_CURRENT_DESKTOP', and
;; `_GTK_WORKAREAS_D<n>'), plus `display-monitors-changed-functions'.
;;
;; Modes via NEOMACS_WORKAREA_MODE:
;;   "ewmh"   - EWMH WM check + _NET_SUPPORTED active on root; runs full matrix
;;   "no-wm"  - No EWMH WM check on root; checks stale _NET_WORKAREA is ignored
;;
;; Output record format:
;;   WORKAREA STEP GX GY GW GH WX WY WW WH AWX AWY AWW AWH HOOKS

(defun neo-wa-emit (line)
  "Write LINE to stderr, then append it to NEOMACS_COMMIT_RESULT_FILE."
  (princ (concat line "\n") 'external-debugging-output)
  (let ((result-file (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (unless result-file (error "NEOMACS_COMMIT_RESULT_FILE is unset"))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat line "\n") nil result-file 'append 'silent))))

(defun neo-wa-fail (err)
  "Report ERR and exit non-zero."
  (ignore-errors (neo-wa-emit (format "COMMIT-EDITING-FAIL %S" err)))
  (kill-emacs 1))

(defun neo-wa-xprop (&rest args)
  "Run xprop with ARGS and signal an error on non-zero exit."
  (let ((rc (apply #'call-process "xprop" nil nil nil args)))
    (unless (eql rc 0)
      (error "xprop %S failed with exit status %S" args rc))))

(defvar neo-wa-hook-count 0)

(defun neo-wa-record (step)
  "Record geometry, workarea, monitor-alist workarea, and hook count for STEP."
  (let* ((geom (frame-monitor-geometry))
         (work (frame-monitor-workarea))
         (attrs (car (display-monitor-attributes-list)))
         (attr-work (cdr (assq 'workarea attrs))))
    (neo-wa-emit
     (format "WORKAREA %s %d %d %d %d %d %d %d %d %d %d %d %d %d"
             step
             (nth 0 geom) (nth 1 geom) (nth 2 geom) (nth 3 geom)
             (nth 0 work) (nth 1 work) (nth 2 work) (nth 3 work)
             (nth 0 attr-work) (nth 1 attr-work) (nth 2 attr-work) (nth 3 attr-work)
             neo-wa-hook-count))))

(defun neo-wa-run ()
  (condition-case err
      (let ((mode (or (getenv "NEOMACS_WORKAREA_MODE") "ewmh")))
        (add-hook 'display-monitors-changed-functions
                  (lambda (_terminal)
                    (setq neo-wa-hook-count (1+ neo-wa-hook-count))))
        (if (equal mode "no-wm")
            (neo-wa-record "no-wm-ignores-stale")
          ;; Startup observation with initial _NET_WORKAREA already set before launch.
          (neo-wa-record "startup-workarea-no-desktop")
          (neo-wa-xprop "-root" "-f" "_NET_CURRENT_DESKTOP" "32c" "-set" "_NET_CURRENT_DESKTOP" "0")
          (neo-wa-record "desktop-0")
          (neo-wa-xprop "-root" "-f" "_NET_WORKAREA" "32c" "-set" "_NET_WORKAREA"
                        "0, 0, 1280, 720, 0, 32, 1280, 640")
          (neo-wa-xprop "-root" "-f" "_NET_CURRENT_DESKTOP" "32c" "-set" "_NET_CURRENT_DESKTOP" "1")
          (neo-wa-record "desktop-1")
          (neo-wa-xprop "-root" "-f" "_NET_CURRENT_DESKTOP" "32c" "-set" "_NET_CURRENT_DESKTOP" "0")
          (neo-wa-xprop "-root" "-f" "_NET_WORKAREA" "32c" "-set" "_NET_WORKAREA"
                        "10, 20, 1250, 680")
          (neo-wa-record "inset-all-sides")
          (neo-wa-xprop "-root" "-f" "_NET_WORKAREA" "32c" "-set" "_NET_WORKAREA"
                        "10, 20, 2000, 680")
          (neo-wa-record "oversized-clamped")
          (neo-wa-xprop "-root" "-f" "_NET_WORKAREA" "32c" "-set" "_NET_WORKAREA"
                        "2000, 2000, 400, 300")
          (neo-wa-record "disjoint-fallback")
          (neo-wa-xprop "-root" "-f" "_NET_WORKAREA" "32c" "-set" "_NET_WORKAREA"
                        "0, 28, 1280, 644")
          (neo-wa-xprop "-root" "-f" "_GTK_WORKAREAS_D0" "32c" "-set" "_GTK_WORKAREAS_D0"
                        "1280, 0, 1280, 720, 0, 50, 1280, 620")
          (neo-wa-record "gtk-workareas-precedence")
          (neo-wa-xprop "-root" "-remove" "_GTK_WORKAREAS_D0")
          (neo-wa-record "after-gtk-removed")
          (neo-wa-xprop "-root" "-remove" "_NET_WORKAREA")
          (neo-wa-record "after-net-removed"))
        (neo-wa-emit "COMMIT-EDITING-PASS")
        (kill-emacs 0))
    (error (neo-wa-fail err))))

(condition-case err
    (progn
      (setq create-lockfiles nil)
      (run-at-time 0 nil #'neo-wa-run))
  (error (neo-wa-fail err)))
