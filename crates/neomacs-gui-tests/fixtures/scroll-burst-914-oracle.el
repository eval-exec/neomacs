;;; -*- lexical-binding: t -*-
;;; GUI oracle probe for #914 key-repeat / queued-burst redisplay parity
;;; (GNU `src/keyboard.c:2694-2721`, `:3424` `input_was_pending` rule).

(setq inhibit-startup-screen t
      ring-bell-function #'ignore
      visible-bell nil)
(when (fboundp 'menu-bar-mode) (menu-bar-mode -1))
(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(when (fboundp 'scroll-bar-mode) (scroll-bar-mode -1))
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))

(defvar neo-914b-active nil)
(defvar neo-914b-cmds 0)
(defvar neo-914b-pre-during 0)
(defvar neo-914b-pre-at-zero 0)
(defvar neo-914b-scroll-count 0)
(defvar neo-914b-done nil)
(defvar neo-914b-records nil)
(defvar neo-914b-case-name nil)
(defvar neo-914b-expected-cmds 15)

(defun neo-914b-make-buffer ()
  (let ((buf (get-buffer-create "*scroll-burst-914*")))
    (with-current-buffer buf
      (erase-buffer)
      (setq-local truncate-lines t)
      (setq-local font-lock-mode nil)
      (let ((face-hash '(:foreground "#8787af"))
            (face-msg '(:foreground "#e4e4e4")))
        (dotimes (i 2500)
          (let ((lstart (point)))
            (insert (propertize (format "%08x " (+ #x10000000 (* i 2654435761))) 'face face-hash))
            (insert (propertize (format "* commit #%04d deterministic burst scroll probe line\n" i)
                                'face face-msg))
            (let ((ov (make-overlay lstart (point))))
              (overlay-put ov 'magit-section i)
              (overlay-put ov 'evaporate t)))))
      (goto-char (point-max))
      (forward-line -1)
      (set-buffer-modified-p nil))
    buf))

(defun neo-914b-busy-ms (ms)
  (let ((deadline (+ (float-time) (/ (float ms) 1000.0))))
    (while (< (float-time) deadline))))

(defun neo-914b-reset (name)
  (setq neo-914b-case-name name
        neo-914b-active nil
        neo-914b-cmds 0
        neo-914b-pre-at-zero 0
        neo-914b-pre-during 0
        neo-914b-scroll-count 0
        neo-914b-done nil)
  (switch-to-buffer (neo-914b-make-buffer))
  (delete-other-windows)
  (goto-char (point-max))
  (forward-line -1)
  (recenter -1)
  (redisplay t))

(defun neo-914b-trigger-slow ()
  "Start burst measurement: signals armed file and busy-waits 250ms so 15 C-b
events queue while input_was_pending is false (GNU keyboard.c:2705-2715)."
  (interactive)
  (unless neo-914b-active
    (neo-914b-reset "slow-trigger-burst15")
    (setq neo-914b-active t)
    (with-temp-file (getenv "NEOMACS_914B_ARM_FILE")
      (insert "ARMED\n"))
    (neo-914b-busy-ms 250)))

(defun neo-914b-scroll-down ()
  (interactive)
  (setq neo-914b-cmds (1+ neo-914b-cmds))
  ;; 15ms per command (> 16.67ms when combined with layout) ensures any
  ;; 60Hz forced-redisplay hook fires on every queued command.
  (neo-914b-busy-ms 15)
  (scroll-down nil)
  (when (and (= neo-914b-cmds neo-914b-expected-cmds)
             (getenv "NEOMACS_914B_DONE_FILE"))
    (with-temp-file (getenv "NEOMACS_914B_DONE_FILE")
      (insert "DONE\n"))))

(defun neo-914b-finish ()
  (interactive)
  (push (format "BURST-914 %s cmds=%d pre0=%d pre_mid=%d win_scroll=%d wstart=%d pt=%d"
                neo-914b-case-name
                neo-914b-cmds
                neo-914b-pre-at-zero
                neo-914b-pre-during
                neo-914b-scroll-count
                (window-start)
                (point))
        neo-914b-records)
  (with-temp-file (getenv "NEOMACS_914B_RESULT_FILE")
    (dolist (line (nreverse neo-914b-records))
      (insert line "\n"))
    (insert "BURST-914-PASS\n"))
  (kill-emacs 0))

(add-hook 'pre-redisplay-functions
          (lambda (_w)
            (when neo-914b-active
              (cond
               ((= neo-914b-cmds 0)
                (setq neo-914b-pre-at-zero (1+ neo-914b-pre-at-zero)))
               ((< neo-914b-cmds neo-914b-expected-cmds)
                (setq neo-914b-pre-during (1+ neo-914b-pre-during)))))))

(add-hook 'window-scroll-functions
          (lambda (_w _s)
            (when neo-914b-active
              (setq neo-914b-scroll-count (1+ neo-914b-scroll-count)))))

(global-set-key (kbd "C-a") #'neo-914b-trigger-slow)
(global-set-key (kbd "C-b") #'neo-914b-scroll-down)
(global-set-key (kbd "C-q") #'neo-914b-finish)

(neo-914b-reset "init")
(run-with-timer
 0.15 nil
 (lambda ()
   (with-temp-file (getenv "NEOMACS_914B_READY_FILE")
     (insert (format "READY %d\n" (window-body-height))))))
