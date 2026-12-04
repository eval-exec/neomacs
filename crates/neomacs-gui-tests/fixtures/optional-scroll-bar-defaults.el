;;; optional-scroll-bar-defaults.el --- GNU optional type defaults -*- lexical-binding: t -*-

(defun neo-scroll-default-state (window)
  (let ((bars (window-scroll-bars window)))
    (list (nth 2 bars) (nth 5 bars) (nth 6 bars))))

(defvar neo-scroll-default-records nil)

;; Let both editors create their real graphical frame before observing it.
(run-with-idle-timer
 0.1 nil
 (lambda ()
   (let ((status 0))
     (condition-case error-data
         (progn
           (set-frame-size (selected-frame) 100 40)
           (set-frame-parameter nil 'vertical-scroll-bars 'right)
           (set-frame-parameter nil 'horizontal-scroll-bars 'bottom)
           (redisplay t)
           (let* ((window (selected-window))
                  (saved (window-scroll-bars window)))
             (unless (and (window-system (window-frame window))
                          (not (window-minibuffer-p window))
                          (>= (window-width window) 60)
                          (>= (window-height window) 20))
               (error "Need a large normal graphical window"))
             (unwind-protect
                 (dolist (case '((omit1)
                                 (omit2 nil)
                                 (omit3 nil nil)
                                 (omit4 nil t nil)
                                 (five-t-t nil t nil t)
                                 (all-nil nil nil nil nil nil)
                                 (six-t-t nil t nil t t)
                                 (explicit-sides nil right nil bottom t)))
                   ;; Reset and assert each starting state so no row depends
                   ;; on the side effects of the previous optional tail.
                   (set-window-scroll-bars window nil t nil t t)
                   (unless (equal (neo-scroll-default-state window) '(t t t))
                     (error "T/T persistent baseline was not established"))
                   (let ((returned (apply #'set-window-scroll-bars
                                          (cons window (cdr case)))))
                     (push (format "SCROLL-DEFAULTS %s %S" (car case)
                                   (neo-scroll-default-state window))
                           neo-scroll-default-records)
                     ;; The existing GNU T/Neo NIL return difference for an
                     ;; unchanged raw T/T state is a separate recorded bug.
                     (push (format "SCROLL-RETURN %s %S" (car case) returned)
                           neo-scroll-default-records)))
               (set-window-scroll-bars window (nth 0 saved) (nth 2 saved)
                                       (nth 3 saved) (nth 5 saved) (nth 6 saved)))))
       (error
        (setq status 2)
        (push (format "SCROLL-ERROR %S" error-data) neo-scroll-default-records)))
     (with-temp-file (getenv "NEOMACS_SCROLL_DEFAULTS_RESULT_FILE")
       (dolist (record (reverse neo-scroll-default-records))
         (insert record "\n"))
       (when (= status 0)
         (insert "SCROLL-DEFAULTS-PASS\n")))
     (kill-emacs status))))
