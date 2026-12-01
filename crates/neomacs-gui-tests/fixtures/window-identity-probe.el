;;; window-identity-probe.el --- observe Wayland app_id and X11 WM_CLASS (#908) -*- lexical-binding: t; -*-

(require 'json)
(require 'subr-x)
(setq inhibit-startup-screen t)

(defun neo-wi--find-sway-sock ()
  (or (getenv "SWAYSOCK")
      (let* ((runtime (getenv "XDG_RUNTIME_DIR"))
             (socks (and runtime (directory-files runtime t "^sway-ipc\\."))))
        (car socks))))

(defun neo-wi--collect-sway-nodes (node pid acc)
  (when (hash-table-p node)
    (when (eql (gethash "pid" node) pid)
      (push (list (gethash "app_id" node) (gethash "name" node)) acc))
    (dolist (key '("nodes" "floating_nodes"))
      (let ((children (gethash key node)))
        (when (vectorp children)
          (dotimes (i (length children))
            (setq acc (neo-wi--collect-sway-nodes (aref children i) pid acc)))))))
  acc)

(defun neo-wi--sway-windows ()
  (let ((sock (neo-wi--find-sway-sock)))
    (unless sock
      (error "sway IPC socket not found"))
    (with-temp-buffer
      (unless (zerop (call-process "swaymsg" nil t nil "-s" sock "-t" "get_tree"))
        (error "swaymsg -t get_tree failed: %s" (buffer-string)))
      (goto-char (point-min))
      (let* ((tree (json-parse-buffer :object-type 'hash-table :array-type 'array))
             (nodes (neo-wi--collect-sway-nodes tree (emacs-pid) nil)))
        (sort nodes (lambda (a b) (string< (or (cadr a) "") (or (cadr b) ""))))))))

(defun neo-wi--x11-windows ()
  (with-temp-buffer
    (unless (zerop (call-process "xdotool" nil t nil "search" "--onlyvisible" "--name" "."))
      (error "xdotool found no viewable windows"))
    (let ((ids (split-string (buffer-string) nil t))
          out)
      (dolist (id ids)
        (with-temp-buffer
          (call-process "xprop" nil t nil "-id" id "WM_CLASS" "WM_NAME")
          (let ((txt (buffer-string))
                (res-name nil)
                (res-class nil)
                (wm-name nil))
            (when (string-match "WM_CLASS(STRING) = \"\\([^\"]*\\)\", \"\\([^\"]*\\)\"" txt)
              (setq res-name (match-string 1 txt)
                    res-class (match-string 2 txt)))
            (when (string-match "WM_NAME(STRING) = \"\\([^\"]*\\)\"" txt)
              (setq wm-name (match-string 1 txt)))
            (when (and res-name res-class)
              (push (list res-name res-class wm-name) out)))))
      (sort out (lambda (a b) (string< (or (nth 2 a) "") (or (nth 2 b) "")))))))

(defun neo-wi--wait-windows (fetch expected-count)
  (let ((deadline (+ (float-time) 15.0))
        (wins nil))
    (while (and (< (length wins) expected-count)
                (< (float-time) deadline))
      (redisplay t)
      (setq wins (ignore-errors (funcall fetch)))
      (when (< (length wins) expected-count)
        (sit-for 0.05)))
    (unless (>= (length wins) expected-count)
      (error "Expected at least %d windows, got %S" expected-count wins))
    wins))

(defun neo-wi--emit (line)
  (let ((coding-system-for-write 'utf-8-unix))
    (write-region (concat line "\n") nil (getenv "NEOMACS_COMMIT_RESULT_FILE") 'append 'silent)))

(run-at-time
 0.3 nil
 (lambda ()
   (condition-case err
       (let* ((backend (getenv "NEOMACS_WINDOW_IDENTITY_BACKEND"))
              (second-name (getenv "NEOMACS_WINDOW_IDENTITY_SECOND_FRAME"))
              (fetch (if (equal backend "wayland")
                         #'neo-wi--sway-windows
                       #'neo-wi--x11-windows))
              (first-wins (neo-wi--wait-windows fetch 1)))
         (neo-wi--emit
          (format "IDENTITY-INITIAL %S %S %S %S"
                  x-resource-name
                  x-resource-class
                  (frame-parameter nil 'name)
                  first-wins))
         (when (and second-name (> (length second-name) 0))
           (make-frame (list (cons 'name second-name)))
           (let ((both-wins (neo-wi--wait-windows fetch 2)))
             (neo-wi--emit (format "IDENTITY-MULTI %S" both-wins))))
         (kill-emacs 0))
     (error
      (ignore-errors
        (neo-wi--emit (format "IDENTITY-FAIL %S" err)))
      (kill-emacs 1)))))
