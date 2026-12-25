;;; neomacs-video-test.el --- End-to-end native video smoke test -*- lexical-binding: t -*-

;;; Commentary:
;; Exercise the same opaque session handle through creation, display, pause,
;; play, and destruction.  Missing native entry points and backend failures are
;; deliberately fatal; this test must not turn an unavailable video API into a
;; successful run.

;;; Code:

(require 'neomacs-video)

(defvar video-test-file
  (or (getenv "NEOMACS_VIDEO_TEST_FILE")
      "/home/exec/Videos/4k_f1.mp4")
  "Path to the video used by the end-to-end smoke test.")

(defvar video-test-handle nil
  "Opaque handle for the test's compositor-owned video session.")

(defvar video-test-failure nil
  "Terminal failure reported by `neomacs-video-error-functions' during the test.")

(defun neomacs-video-test--fail (fmt &rest args)
  "Report a fatal video smoke test failure and exit non-zero."
  (let ((msg (apply #'format fmt args)))
    (message "Video smoke test FAILED: %s" msg)
    (princ (format "Video smoke test FAILED: %s\n" msg)
           #'external-debugging-output)
    (when (and video-test-handle (neomacs-video-p video-test-handle))
      (ignore-errors (neomacs-video-destroy video-test-handle)))
    (kill-emacs 1)))

(defun neomacs-video-test--session-diagnostics ()
  "Return the diagnostics plist for `video-test-handle', or nil."
  (when (and video-test-handle (neomacs-video-p video-test-handle))
    (car (plist-get (neomacs-video-diagnostics video-test-handle) :sessions))))

(defun neomacs-video-test--assert-healthy (&optional require-frames)
  "Fail immediately if `video-test-handle' entered a failure state.
When REQUIRE-FRAMES is non-nil, also require that at least one frame was
decoded and imported."
  (when video-test-failure
    (neomacs-video-test--fail "backend error: %s" video-test-failure))
  (let* ((session (neomacs-video-test--session-diagnostics))
         (state (plist-get session :state))
         (terminal-error (plist-get session :terminal-error))
         (decoded (or (plist-get session :decoded-frames) 0))
         (imported (or (plist-get session :imported-frames) 0)))
    (when terminal-error
      (neomacs-video-test--fail "session %s failed: %s"
                                (plist-get session :id)
                                terminal-error))
    (when (eq state 'failed)
      (neomacs-video-test--fail "session %s entered failed state: %S"
                                (plist-get session :id)
                                session))
    (when require-frames
      (unless session
        (neomacs-video-test--fail "no video session diagnostics found for %S"
                                  video-test-handle))
      (unless (and (> decoded 0) (> imported 0))
        (neomacs-video-test--fail
         "video produced no frames (state=%S decoded=%d imported=%d): %S"
         state decoded imported session)))))

(defun neomacs-video-test--on-backend-error (id err)
  "Fail the smoke test immediately when the render thread reports an error."
  (setq video-test-failure (format "video %s: %s" id err))
  (neomacs-video-test--fail "render thread reported failure for video %s: %s"
                            id err))

(defun neomacs-video-test ()
  "Open, display, and play `video-test-file'."
  (setq inhibit-startup-screen t)
  (unless (file-readable-p video-test-file)
    (neomacs-video-test--fail "Video test file is not readable: %s"
                              video-test-file))
  (add-hook 'neomacs-video-error-functions #'neomacs-video-test--on-backend-error)
  ;; Ensure the default 80-column frame can present the 800x450 video box
  ;; without clipping the display object offscreen on smaller test displays.
  (when (and (display-graphic-p)
             (< (window-body-width nil t) 820))
    (set-frame-size (selected-frame) 880 680 t))
  (let ((buffer (get-buffer-create "*Neomacs Video Test*")))
    (switch-to-buffer buffer)
    (erase-buffer)
    (insert "*** Neomacs Inline Video Test ***\n\n")
    (insert (format "Video file: %s\n" video-test-file))
    (insert (format "File size: %s\n\n"
                    (file-size-human-readable
                     (file-attribute-size (file-attributes video-test-file)))))
    (setq video-test-handle
          (neomacs-video-insert video-test-file 800 450 0 t))
    (unless (neomacs-video-p video-test-handle)
      (neomacs-video-test--fail "neomacs-video-insert returned no video handle: %S"
                                video-test-handle))
    (insert "\n\nNative video session created and playback requested.\n")
    (insert (format "Handle: %S\n" video-test-handle))
    (insert "Controls: p play, s stop, SPC pause/play\n")
    (goto-char (point-min))
    ;; Prove that controls address the same live session.  Frame production is
    ;; driven by the native backend and render-loop wakeups, not a Lisp timer.
    (run-at-time 2 nil
                 (lambda ()
                   (neomacs-video-test--assert-healthy nil)
                   (neomacs-video-pause video-test-handle)
                   (message "Video smoke test: paused %S" video-test-handle)))
    (run-at-time 3 nil
                 (lambda ()
                   (neomacs-video-test--assert-healthy nil)
                   (neomacs-video-play video-test-handle)
                   (message "Video smoke test: resumed %S" video-test-handle)))
    (message "Video smoke test: playing %S" video-test-handle)))

(neomacs-video-test)

(run-at-time 8 nil
             (lambda ()
               (neomacs-video-test--assert-healthy t)
               (let ((session (neomacs-video-test--session-diagnostics)))
                 (message "Video smoke test complete: decoder=%S path=%S decoded=%S imported=%S"
                          (plist-get session :decoder)
                          (plist-get session :frame-path)
                          (plist-get session :decoded-frames)
                          (plist-get session :imported-frames)))
               (neomacs-video-destroy video-test-handle)
               (kill-emacs 0)))

;;; neomacs-video-test.el ends here
