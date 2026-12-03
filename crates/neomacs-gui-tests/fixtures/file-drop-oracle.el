;;; file-drop-oracle.el --- #875 X11 XDND file/directory drop oracle fixture -*- lexical-binding: t; -*-

(require 'json)

(defvar file-drop-oracle--ready-file (getenv "NEOMACS_DROP_TEST_READY"))
(defvar file-drop-oracle--phase1-file (getenv "NEOMACS_DROP_TEST_PHASE1"))
(defvar file-drop-oracle--out-file (getenv "NEOMACS_DROP_TEST_OUT"))
(defvar file-drop-oracle--done-file (getenv "NEOMACS_DROP_TEST_DONE"))
(defvar file-drop-oracle--expected-file (getenv "NEOMACS_DROP_TEST_FILE"))
(defvar file-drop-oracle--expected-dir (getenv "NEOMACS_DROP_TEST_DIR"))
(defvar file-drop-oracle--phase 1)
(defvar file-drop-oracle--phase1-result nil)

(defun file-drop-oracle--write-json (path data)
  (let ((tmp (concat path ".tmp")))
    (with-temp-file tmp
      (insert (json-encode data)))
    (rename-file tmp path t)))

(defun file-drop-oracle--poll ()
  (let* ((win (selected-window))
         (buf (window-buffer win)))
    (cond
     ((= file-drop-oracle--phase 1)
      (let ((fname (with-current-buffer buf (buffer-file-name))))
        (when (and fname
                   (string= (file-truename fname)
                            (file-truename file-drop-oracle--expected-file)))
          (setq file-drop-oracle--phase1-result
                `((file . ,(file-truename fname))
                  (content . ,(with-current-buffer buf (buffer-string)))
                  (current_matches_window . ,(if (eq (current-buffer) buf) t :json-false))))
          (setq file-drop-oracle--phase 2)
          (file-drop-oracle--write-json
           file-drop-oracle--phase1-file
           file-drop-oracle--phase1-result))))
     ((= file-drop-oracle--phase 2)
      (when (with-current-buffer buf (derived-mode-p 'dired-mode))
        (let ((dir (with-current-buffer buf (file-truename default-directory)))
              (expected (file-name-as-directory
                         (file-truename file-drop-oracle--expected-dir))))
          (when (string= dir expected)
            (setq file-drop-oracle--phase 3)
            (file-drop-oracle--write-json
             file-drop-oracle--out-file
             `((file_drop . ,file-drop-oracle--phase1-result)
               (dir_drop . ((mode . ,(symbol-name
                                      (with-current-buffer buf major-mode)))
                            (directory . ,dir)
                            (current_matches_window . ,(if (eq (current-buffer) buf) t :json-false))))))
            (unless (and file-drop-oracle--done-file
                         (not (string-empty-p file-drop-oracle--done-file)))
              (kill-emacs 0))))))
     ((= file-drop-oracle--phase 3)
      ;; Wait until the XDND driver confirms `XdndFinished' was received on
      ;; drop #2 before exiting; otherwise `(kill-emacs 0)' can race either
      ;; GNU's `unwind-protect' in `x-dnd-handle-xdnd' (lisp/x-dnd.el:963-983)
      ;; or Neomacs's `winit-x11' `send_finished' XCB flush.
      (when (and file-drop-oracle--done-file
                 (file-exists-p file-drop-oracle--done-file))
        (kill-emacs 0))))))

(defun file-drop-oracle--start ()
  (let ((wid (or (frame-parameter nil 'outer-window-id)
                 (frame-parameter nil 'window-id))))
    (file-drop-oracle--write-json
     file-drop-oracle--ready-file
     `((ready . t)
       (window_id . ,wid)
       (window_system . ,(symbol-name window-system))))
    (run-with-timer 0.05 0.05 #'file-drop-oracle--poll)))

(add-hook 'emacs-startup-hook
          (lambda ()
            (run-with-timer 0.1 nil #'file-drop-oracle--start)))
