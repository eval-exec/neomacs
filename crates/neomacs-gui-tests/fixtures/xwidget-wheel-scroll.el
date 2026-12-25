;;; xwidget-wheel-scroll.el --- Issue #1419 xwidget wheel GUI fixture -*- lexical-binding: t -*-

(require 'json)
(require 'url-util)
(require 'xwidget)

(defconst neomacs-gui-xwidget-wheel-control
  (or (getenv "NEOMACS_GUI_XWIDGET_WHEEL_CONTROL")
      (error "NEOMACS_GUI_XWIDGET_WHEEL_CONTROL must be set")))

(defconst neomacs-gui-xwidget-wheel-expect-webview
  (equal (getenv "NEOMACS_GUI_TEST_WEBVIEW") "1"))

(defconst neomacs-gui-xwidget-wheel-page
  (concat
   "data:text/html,"
   (url-hexify-string
    (concat "<body style=\"margin:0\">"
            (mapconcat
             (lambda (i)
               (format "<div style=\"height:200px;font:40px monospace;line-height:200px;color:#fff;background:hsl(%d,80%%,40%%)\">band %02d</div>"
                       (* i 6) i))
             (number-sequence 0 59) "")
            "</body>"))))

(defvar neomacs-gui-xwidget-wheel--before nil)

(defun neomacs-gui-xwidget-wheel--write-json (path value)
  (let ((dir (file-name-directory path)))
    (when dir
      (make-directory dir t)))
  (let ((tmp (concat path ".tmp")))
    (with-temp-file tmp
      (insert (json-encode value)))
    (rename-file tmp path t)))

(defun neomacs-gui-xwidget-wheel--snapshot-state (scroll-y)
  (let* ((win (selected-window))
         (edges (window-inside-pixel-edges win))
         (frame-pos (frame-position (selected-frame)))
         (cx (/ (+ (nth 0 edges) (nth 2 edges)) 2))
         (cy (/ (+ (nth 1 edges) (nth 3 edges)) 2)))
    `((window_start . ,(window-start win))
      (point . ,(point))
      (vscroll . ,(window-vscroll win t))
      (center_x . ,cx)
      (center_y . ,cy)
      (desktop_x . ,(+ (max 0 (car frame-pos)) cx))
      (desktop_y . ,(+ (max 0 (cdr frame-pos)) cy))
      (scroll_y . ,(or scroll-y :null)))))

(defun neomacs-gui-xwidget-wheel--query-scroll-y (callback)
  (let ((session (xwidget-webkit-current-session)))
    (if (and neomacs-gui-xwidget-wheel-expect-webview session)
        (xwidget-webkit-execute-script session "window.scrollY" callback)
      (funcall callback nil))))

(defun neomacs-gui-xwidget-wheel--finish (scroll-y)
  (force-window-update)
  (redisplay t)
  (let ((snap-json (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON"))
        (snap-txt (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_TXT"))
        (state-path (getenv "NEOMACS_GUI_STATE_JSON"))
        (after (neomacs-gui-xwidget-wheel--snapshot-state scroll-y)))
    (when (and snap-json (fboundp 'neomacs--write-frame-snapshot))
      (make-directory (file-name-directory snap-json) t)
      (neomacs--write-frame-snapshot snap-json t 'json))
    (when (and snap-txt (fboundp 'neomacs--write-frame-snapshot))
      (make-directory (file-name-directory snap-txt) t)
      (neomacs--write-frame-snapshot snap-txt t 'text-faces))
    (when state-path
      (neomacs-gui-xwidget-wheel--write-json
       state-path
       `((before . ,neomacs-gui-xwidget-wheel--before)
         (after . ,after)))))
  (run-at-time 0.1 nil (lambda () (kill-emacs 0))))

(defun neomacs-gui-xwidget-wheel--wait-done ()
  (let ((done-path (expand-file-name "wheel-done" neomacs-gui-xwidget-wheel-control))
        (stop-path (expand-file-name "stop" neomacs-gui-xwidget-wheel-control)))
    (cond
     ((file-exists-p stop-path)
      (kill-emacs 1))
     ((file-exists-p done-path)
      ;; Let WPE settle the last wheel delta before querying window.scrollY.
      (run-at-time 0.35 nil
                   (lambda ()
                     (neomacs-gui-xwidget-wheel--query-scroll-y
                      #'neomacs-gui-xwidget-wheel--finish))))
     (t
      (run-at-time 0.05 nil #'neomacs-gui-xwidget-wheel--wait-done)))))

(defun neomacs-gui-xwidget-wheel--wait-ready ()
  (let ((session (xwidget-webkit-current-session)))
    (if (and session
             (or (not neomacs-gui-xwidget-wheel-expect-webview)
                 (>= (xwidget-webkit-estimated-load-progress session) 1.0)))
        (progn
          (force-window-update)
          (redisplay t)
          (neomacs-gui-xwidget-wheel--query-scroll-y
           (lambda (scroll-y)
             (setq neomacs-gui-xwidget-wheel--before
                   (neomacs-gui-xwidget-wheel--snapshot-state scroll-y))
             (neomacs-gui-xwidget-wheel--write-json
              (expand-file-name "ready.json" neomacs-gui-xwidget-wheel-control)
              neomacs-gui-xwidget-wheel--before)
             (run-at-time 0.05 nil #'neomacs-gui-xwidget-wheel--wait-done))))
      (run-at-time 0.1 nil #'neomacs-gui-xwidget-wheel--wait-ready))))

(xwidget-webkit-browse-url neomacs-gui-xwidget-wheel-page)
(run-at-time 0.3 nil #'neomacs-gui-xwidget-wheel--wait-ready)
