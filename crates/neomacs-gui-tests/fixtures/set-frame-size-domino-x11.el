;;; set-frame-size-domino-x11.el --- F6(3) GUI regression for resize-serial domino -*- lexical-binding: t -*-

;; Regression fixture for the resize-completion domino class:
;; 1. Immediately after primary frame adoption (once initial GPU startup and
;;    first presentation have completed, before any resize), queue a no-op
;;    `set-frame-size' without waiting (`x-wait-for-event-timeout' nil) and
;;    immediately issue `(set-frame-size (selected-frame) 60 20)'. A spurious
;;    untagged `WindowResize' from the no-op must not retire the 60x20 request.
;; 2. Next, queue a real resize to 75x23 without waiting and immediately issue
;;    `(set-frame-size (selected-frame) 60 20)'. A late ConfigureNotify for 75x23
;;    must not retire the newer 60x20 request.

(defun neo-domino-emit (line)
  (let ((out (or (getenv "NEOMACS_SFS_DOMINO_RESULT_FILE")
                 (error "NEOMACS_SFS_DOMINO_RESULT_FILE not set"))))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat line "\n") nil out 'append 'silent))))

(defvar neo-domino-ready-deadline 0)

(defun neo-domino-primary-presented-p ()
  "Return non-nil once the render thread has adopted and presented the primary frame."
  (when (fboundp 'neomacs--frame-snapshot)
    (ignore-errors
      (let* ((json (neomacs--frame-snapshot nil 'display-debug))
             (parsed (json-parse-string json :object-type 'alist))
             (presented (cdr (assq 'last_presented parsed))))
        (and (vectorp presented) (> (length presented) 0))))))

(defun neo-domino-run ()
  (condition-case err
      (progn
        (let* ((w (frame-width))
               (h (frame-height))
               (t0 (float-time)))
          (let ((x-wait-for-event-timeout nil))
            (set-frame-size (selected-frame) w h))
          ;; Generous wait bound (2.0s) distinguishes premature retirement
          ;; (the domino bug, which returns immediately with old geometry)
          ;; from extreme host-load ConfigureNotify latency (>0.1s).
          (let ((x-wait-for-event-timeout 2.0))
            (set-frame-size (selected-frame) 60 20))
          (neo-domino-emit
           (format "DOMINO-NOOP fw=%d fh=%d init_w=%d init_h=%d dt=%.3f"
                   (frame-width) (frame-height) w h (- (float-time) t0))))

        ;; Now trigger a real earlier resize without waiting, immediately
        ;; followed by a newer target size (60x20).
        (let ((t1 (float-time)))
          (let ((x-wait-for-event-timeout nil))
            (set-frame-size (selected-frame) 75 23))
          (let ((x-wait-for-event-timeout 2.0))
            (set-frame-size (selected-frame) 60 20))
          (neo-domino-emit
           (format "DOMINO-REAL fw=%d fh=%d dt=%.3f"
                   (frame-width) (frame-height) (- (float-time) t1))))

        (neo-domino-emit "DOMINO-PASS")
        (kill-emacs 0))
    (error
     (ignore-errors (neo-domino-emit (format "DOMINO-FAIL %S" err)))
     (kill-emacs 1))))

(defun neo-domino-await-adopted ()
  (condition-case err
      (progn
        (redisplay t)
        (cond
         ((neo-domino-primary-presented-p)
          (neo-domino-run))
         ((> (float-time) neo-domino-ready-deadline)
          (neo-domino-emit "DOMINO-FAIL adopt-timeout")
          (kill-emacs 1))
         (t
          (run-at-time 0.02 nil #'neo-domino-await-adopted))))
    (error
     (ignore-errors (neo-domino-emit (format "DOMINO-FAIL %S" err)))
     (kill-emacs 1))))

(add-hook 'window-setup-hook
          (lambda ()
            (setq neo-domino-ready-deadline (+ (float-time) 15))
            (run-at-time 0.02 nil #'neo-domino-await-adopted)))
