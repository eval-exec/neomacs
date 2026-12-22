;;; gui-startup.el --- GUI startup phase timeline -*- lexical-binding: t; -*-

;; Loaded by `-l' inside `command-line-1', so `before-init-time' and
;; `after-init-time' are already set and `window-setup-hook' is still to
;; run (startup.el runs it after `command-line' returns).  The hook stamps
;; window setup and arms a zero timer; the timer fires in the command loop,
;; forces a redisplay and stamps its return.  An editor with a renderer
;; timeline (`NEOMACS_STARTUP_TIMELINE') presents asynchronously, so the
;; fixture then waits until that file records the first presentation and
;; returns its text for the harness to parse.  All stamps are wall-clock
;; microseconds since the epoch, the clock the harness stamped the launch on.

(require 'json)

(defconst neomacs-perf-startup--first-frame-timeout 10.0
  "Seconds to wait for the renderer timeline's first presentation.")

(defvar neomacs-perf-startup--window-setup-us nil)

(defun neomacs-perf-startup--us (time)
  "TIME as integer microseconds since the epoch; nil means now."
  (car (time-convert time 1000000)))

(defun neomacs-perf-startup--stamp (time)
  "TIME in microseconds, or nil (JSON null) for a stamp never reached."
  (and time (neomacs-perf-startup--us time)))

(defun neomacs-perf-startup--env (name)
  (or (getenv name)
      (error "required performance environment variable %s is absent" name)))

(defun neomacs-perf-startup--read (path)
  (when (file-exists-p path)
    (with-temp-buffer
      (insert-file-contents path)
      (buffer-string))))

(defun neomacs-perf-startup--await-first-frame (path)
  "Return the timeline text at PATH once it records the first presentation."
  (let ((deadline (+ (float-time) neomacs-perf-startup--first-frame-timeout))
        (text nil))
    (while (and (not (and (setq text (neomacs-perf-startup--read path))
                          (string-search "\"first-frame-presented\"" text)))
                (< (float-time) deadline))
      (sleep-for 0.005))
    (unless (and text (string-search "\"first-frame-presented\"" text))
      (error "renderer timeline %s recorded no first-frame-presented within %ss"
             path neomacs-perf-startup--first-frame-timeout))
    text))

(defun neomacs-perf-startup--finish ()
  (let ((status "error")
        (error-message nil)
        (exit-code 2)
        (result-path (getenv "NEOMACS_PERF_RESULT"))
        (sentinel-path (getenv "SENTINEL"))
        (iterations 0)
        (launch-us nil)
        (first-redisplay-us nil)
        (renderer-timeline nil))
    (condition-case error-data
        (progn
          (unless (display-graphic-p)
            (error "gui-startup requires a graphical frame"))
          (redisplay t)
          (setq first-redisplay-us (neomacs-perf-startup--us nil))
          (setq iterations (string-to-number
                            (neomacs-perf-startup--env "NEOMACS_PERF_ITERATIONS"))
                launch-us (string-to-number
                           (neomacs-perf-startup--env "NEOMACS_PERF_LAUNCH_UNIX_US")))
          (unless neomacs-perf-startup--window-setup-us
            (error "window-setup-hook never ran"))
          (let ((timeline (getenv "NEOMACS_STARTUP_TIMELINE")))
            (when (and timeline (not (string-empty-p timeline)))
              (setq renderer-timeline
                    (neomacs-perf-startup--await-first-frame timeline))))
          (setq status "ok"
                exit-code 0))
      (error
       (setq error-message (error-message-string error-data))
       (message "gui-startup failed: %s" error-message)))
    (when result-path
      (with-temp-file result-path
        (insert
         (json-serialize
          `((schema_version . 1)
            (scenario . "gui-startup")
            (status . ,status)
            (iterations . ,iterations)
            (launch_unix_us . ,launch-us)
            (before_init_unix_us . ,(neomacs-perf-startup--stamp before-init-time))
            (after_init_unix_us . ,(neomacs-perf-startup--stamp after-init-time))
            (window_setup_unix_us . ,neomacs-perf-startup--window-setup-us)
            (first_redisplay_unix_us . ,first-redisplay-us)
            (renderer_timeline . ,renderer-timeline)
            (error . ,error-message))
          :false-object :json-false :null-object nil))))
    (when sentinel-path
      (write-region "done\n" nil sentinel-path nil 'silent))
    (kill-emacs exit-code)))

(defun neomacs-perf-startup--window-setup ()
  (setq neomacs-perf-startup--window-setup-us (neomacs-perf-startup--us nil))
  (run-at-time 0 nil #'neomacs-perf-startup--finish))

(if noninteractive
    (neomacs-perf-startup--finish)
  (add-hook 'window-setup-hook #'neomacs-perf-startup--window-setup))

;;; gui-startup.el ends here
