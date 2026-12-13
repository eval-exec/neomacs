;;; header-line-svg-height.el --- #982 dynamic SVG header height -*- lexical-binding: t; -*-

;; A header line whose only content is a space replaced by an SVG. The SVG
;; bytes change every 50 ms. Samples of `window-header-line-height' and
;; `window-body-height' every 30 ms must stay on the SVG's 40 px height.
;; GNU `lookup_image' sizes that image before the header row is kept.

(setq inhibit-startup-screen t
      initial-scratch-message nil
      create-lockfiles nil)

;; Drop the bars before the first redisplay. Doing it inside the sample
;; timer resizes the frame while samples are already being taken.
(menu-bar-mode -1)
(tool-bar-mode -1)
(blink-cursor-mode -1)

(defvar neo-svg982-n 0)
(defvar neo-svg982-rows nil)
(defvar neo-svg982-gen nil)
(defvar neo-svg982-sample nil)
(defvar neo-svg982-starter nil)
(defvar neo-svg982-last-frame-height nil)
(defvar neo-svg982-stable-samples 0)

(defun neo-svg982-svg ()
  "Return a fresh 80 by 40 SVG."
  (format "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"40\"><rect width=\"80\" height=\"40\" fill=\"#%02x2020\"/></svg>"
          neo-svg982-n))

(defun neo-svg982-emit (line)
  "Write LINE to stderr and to NEOMACS_COMMIT_RESULT_FILE."
  (princ (concat line "\n") 'external-debugging-output)
  (let ((file (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (when file
      (let ((coding-system-for-write 'utf-8-unix)
            (create-lockfiles nil))
        (write-region (concat line "\n") nil file 'append 'silent)))))

(defun neo-svg982-finish ()
  "Emit the sample summary and exit."
  (when neo-svg982-starter (cancel-timer neo-svg982-starter))
  (when neo-svg982-gen (cancel-timer neo-svg982-gen))
  (when neo-svg982-sample (cancel-timer neo-svg982-sample))
  (let* ((rows (reverse neo-svg982-rows))
         (headers (mapcar #'car rows))
         (bodies (mapcar #'cadr rows)))
    (if (null rows)
        (neo-svg982-emit "HEADER-SVG-ERROR no-samples")
      (neo-svg982-emit
       (format "HEADER-SVG-SUMMARY graphic=%s samples=%d header-min=%d header-max=%d body-min=%d body-max=%d"
               (if (display-graphic-p) "t" "nil")
               (length rows)
               (apply #'min headers)
               (apply #'max headers)
               (apply #'min bodies)
               (apply #'max bodies)))
      (dolist (row rows)
        (neo-svg982-emit (format "HEADER-SVG-SAMPLE %d %d" (car row) (cadr row))))))
  (kill-emacs 0))

(defun neo-svg982-fail (err)
  "Emit ERR and exit."
  (neo-svg982-emit (format "HEADER-SVG-ERROR %S" err))
  (kill-emacs 1))

(run-at-time 8 nil #'neo-svg982-finish)
(defun neo-svg982-start ()
  "Start the generating and sampling timers once the frame has settled."
  (setq neo-svg982-gen
        (run-at-time
         0 0.05
         (lambda ()
           (setq neo-svg982-n (% (1+ neo-svg982-n) 180))
           (force-mode-line-update t))))
  (setq neo-svg982-sample
        (run-at-time
         0 0.03
         (lambda ()
           (redisplay t)
           (push (list (window-header-line-height)
                       (window-body-height nil t))
                 neo-svg982-rows)
           (when (>= (length neo-svg982-rows) 40)
             (neo-svg982-finish))))))

(defun neo-svg982-await-settled-frame ()
  "Sample until the frame size is observed stable across two redisplays.
No fixed delay: the bars have been disabled at load time, and sampling
starts only after the frame has visibly stopped resizing on both GNU and
Neomacs."
  (redisplay t)
  (let ((height (frame-pixel-height)))
    (if (equal height neo-svg982-last-frame-height)
        (progn
          (setq neo-svg982-stable-samples
                (1+ neo-svg982-stable-samples))
          (when (>= neo-svg982-stable-samples 2)
            (cancel-timer neo-svg982-starter)
            (neo-svg982-start)))
      (setq neo-svg982-stable-samples 0))
    (setq neo-svg982-last-frame-height height)))

(run-at-time
 0 nil
 (lambda ()
   (condition-case err
       (progn
         (switch-to-buffer (get-buffer-create "svg-header"))
         (erase-buffer)
         (insert "line one\nline two\nline three\n")
         (goto-char (point-min))
         (setq header-line-format
               '(:eval (propertize " "
                                    'display
                                    (create-image (neo-svg982-svg) 'svg t :scale 1))))
         (force-mode-line-update t)
         (redisplay t)
         (setq neo-svg982-starter
               (run-at-time 0 0.03 #'neo-svg982-await-settled-frame)))
     (error (neo-svg982-fail err)))))
