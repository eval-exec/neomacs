;;; backdrop-blur-gui.el --- End-to-end GPU backdrop blur GUI verification -*- lexical-binding: t -*-

;; Drives three deterministic phases over a sharp white|black split scene and
;; synchronizes with the Rust harness via phase-ready JSON / ack files so each
;; `grim` compositor capture observes the exact settled visual state with zero
;; wall-clock races:
;;   1. `child-blur-on': global `neomacs-backdrop-blur-mode' is nil, while a
;;      translucent child frame straddling the white|black seam enables
;;      `(backdrop-blur . t)' and `(backdrop-blur-radius . 16)'.
;;   2. `child-blur-disabled': global `neomacs-backdrop-blur-mode' is turned on
;;      (frosted mode-line + global child blur), while the child frame opts out
;;      via `(modify-frame-parameters popup '((backdrop-blur . disabled)))'.
;;   3. `retained-static-stable': the child frame is deleted and a visible
;;      blinking box cursor is restored on the left split window so the root
;;      frame enters `RetainedStatic' with frosted mode-line active across real
;;      cursor-blink ticks.

(require 'json)
(require 'face-remap)

(defvar backdrop-blur-gui--popup nil)
(defvar backdrop-blur-gui--left-win nil)
(defvar backdrop-blur-gui--seam-x 0)
(defvar backdrop-blur-gui--child-x 0)
(defvar backdrop-blur-gui--child-y 0)
(defvar backdrop-blur-gui--child-w 200)
(defvar backdrop-blur-gui--child-h 140)
(defvar backdrop-blur-gui--mode-line-y 0)
(defvar backdrop-blur-gui--mode-line-h 0)
(defvar backdrop-blur-gui--frame-w 0)
(defvar backdrop-blur-gui--frame-h 0)

(defun backdrop-blur-gui--dir ()
  (getenv "NEOMACS_GUI_BLUR_DIR"))

(defun backdrop-blur-gui--write-phase (phase)
  (let* ((dir (backdrop-blur-gui--dir))
         (target (expand-file-name (format "ready-%s.json" phase) dir))
         (pending (concat target ".pending"))
         (payload
          `((phase . ,phase)
            (seam_x . ,backdrop-blur-gui--seam-x)
            (child_x . ,backdrop-blur-gui--child-x)
            (child_y . ,backdrop-blur-gui--child-y)
            (child_w . ,backdrop-blur-gui--child-w)
            (child_h . ,backdrop-blur-gui--child-h)
            (mode_line_y . ,backdrop-blur-gui--mode-line-y)
            (mode_line_h . ,backdrop-blur-gui--mode-line-h)
            (frame_w . ,backdrop-blur-gui--frame-w)
            (frame_h . ,backdrop-blur-gui--frame-h)
            (popup_blur_param . ,(and (frame-live-p backdrop-blur-gui--popup)
                                      (frame-parameter backdrop-blur-gui--popup 'backdrop-blur)))
            (popup_radius_param . ,(and (frame-live-p backdrop-blur-gui--popup)
                                        (frame-parameter backdrop-blur-gui--popup 'backdrop-blur-radius)))
            (global_blur_mode . ,(if (bound-and-true-p neomacs-backdrop-blur-mode) t :json-false)))))
    (with-temp-file pending
      (insert (json-encode payload)))
    (rename-file pending target t)))

(defun backdrop-blur-gui--after-ack (phase next-fn)
  (let ((ack (expand-file-name (format "ack-%s" phase) (backdrop-blur-gui--dir)))
        (timer nil))
    (setq timer
          (run-with-timer
           0.05 0.05
           (lambda ()
             (when (file-exists-p ack)
               (cancel-timer timer)
               (funcall next-fn)))))))

(defun backdrop-blur-gui--phase-3 ()
  (when (frame-live-p backdrop-blur-gui--popup)
    (delete-frame backdrop-blur-gui--popup))
  (setq backdrop-blur-gui--popup nil)
  ;; Restore a visible blinking box cursor on the left window so RetainedStatic
  ;; genuinely executes cursor-blink compositing over the baked frosted mode-line.
  (select-window backdrop-blur-gui--left-win)
  (with-current-buffer "*blur-left*"
    (setq-local cursor-type 'box)
    (goto-char (point-min)))
  (set-face-attribute 'cursor nil :background "#000000")
  (setq blink-cursor-interval 0.15
        blink-cursor-delay 0.05)
  (blink-cursor-mode 1)
  (redisplay t)
  ;; Give the compositor two frames to drop the child frame and bake RetainedStatic.
  (run-at-time 0.3 nil
               (lambda ()
                 (backdrop-blur-gui--write-phase "retained-static-stable")
                 (backdrop-blur-gui--after-ack
                  "retained-static-stable"
                  (lambda () (kill-emacs 0))))))

(defun backdrop-blur-gui--phase-2 ()
  ;; Turn on global GPU backdrop blur (frosted mode-line + global child blur)
  ;; while explicitly disabling blur on this specific child frame.
  (neomacs-backdrop-blur-mode 1)
  (modify-frame-parameters
   backdrop-blur-gui--popup
   '((backdrop-blur . disabled)))
  (redisplay t)
  (run-at-time 0.3 nil
               (lambda ()
                 (backdrop-blur-gui--write-phase "child-blur-disabled")
                 (backdrop-blur-gui--after-ack
                  "child-blur-disabled"
                  #'backdrop-blur-gui--phase-3))))

(defun backdrop-blur-gui--setup ()
  ;; Clean, high-contrast split scene: zero extra chrome or animations.
  (menu-bar-mode -1)
  (tool-bar-mode -1)
  (scroll-bar-mode -1)
  (fringe-mode 0)
  (blink-cursor-mode -1)
  (when (fboundp 'window-divider-mode)
    (window-divider-mode -1))
  (set-face-attribute 'vertical-border nil :foreground "#000000" :background "#000000")
  (set-face-attribute 'mode-line nil :background "#202020" :foreground "#ffffff" :box nil)
  (set-face-attribute 'mode-line-inactive nil :background "#202020" :foreground "#cccccc" :box nil)
  ;; Disable child-frame lifecycle animations so frames settle immediately.
  (when (boundp 'neomacs-child-frame-animations-enabled)
    (customize-set-variable 'neomacs-child-frame-animations-enabled nil))
  ;; Ensure global GPU backdrop blur starts OFF so Phase 1 proves per-frame opt-in.
  (neomacs-backdrop-blur-mode -1)

  (delete-other-windows)
  (let* ((left-buf (get-buffer-create "*blur-left*"))
         (right-buf (get-buffer-create "*blur-right*"))
         (left-win (selected-window))
         (right-win (split-window-right)))
    (setq backdrop-blur-gui--left-win left-win)
    (set-window-buffer left-win left-buf)
    (set-window-buffer right-win right-buf)
    (with-current-buffer left-buf
      (erase-buffer)
      (insert " ")
      (goto-char (point-min))
      (setq-local mode-line-format " ")
      (setq-local cursor-type nil)
      (face-remap-add-relative 'default :background "#ffffff" :foreground "#ffffff"))
    (with-current-buffer right-buf
      (erase-buffer)
      (setq-local mode-line-format " ")
      (setq-local cursor-type nil)
      (face-remap-add-relative 'default :background "#000000" :foreground "#000000"))
    (redisplay t)

    (let* ((edges (window-pixel-edges left-win))
           (seam-x (nth 2 edges))
           (frame-w (frame-pixel-width (selected-frame)))
           (frame-h (frame-pixel-height (selected-frame)))
           (ml-h (window-mode-line-height left-win))
           (win-bottom (nth 3 edges))
           (ml-y (max 0 (- win-bottom ml-h)))
           (child-w backdrop-blur-gui--child-w)
           (child-h backdrop-blur-gui--child-h)
           (child-x (max 16 (- seam-x (/ child-w 2))))
           (child-y 140))
      (setq backdrop-blur-gui--seam-x seam-x
            backdrop-blur-gui--child-x child-x
            backdrop-blur-gui--child-y child-y
            backdrop-blur-gui--mode-line-y ml-y
            backdrop-blur-gui--mode-line-h ml-h
            backdrop-blur-gui--frame-w frame-w
            backdrop-blur-gui--frame-h frame-h)

      (setq backdrop-blur-gui--popup
            (make-frame `((parent-frame . ,(selected-frame))
                          (minibuffer . nil)
                          (visibility . t)
                          (left . (+ ,child-x))
                          (top . (+ ,child-y))
                          (width . (text-pixels . ,child-w))
                          (height . (text-pixels . ,child-h))
                          (background-color . "#404040")
                          (alpha-background . 20)
                          (backdrop-blur . t)
                          (backdrop-blur-radius . 16)
                          (internal-border-width . 0)
                          (child-frame-border-width . 0)
                          (undecorated . t)
                          (menu-bar-lines . 0)
                          (tool-bar-lines . 0)
                          (tab-bar-lines . 0)
                          (left-fringe . 0)
                          (right-fringe . 0)
                          (vertical-scroll-bars . nil)
                          (horizontal-scroll-bars . nil))))
      (let ((popup-buf (get-buffer-create "*blur-popup*")))
        (with-current-buffer popup-buf
          (erase-buffer)
          (setq-local mode-line-format nil)
          (setq-local cursor-type nil))
        (set-window-buffer (frame-root-window backdrop-blur-gui--popup) popup-buf))
      (redisplay t)
      (run-at-time 0.35 nil
                   (lambda ()
                     (backdrop-blur-gui--write-phase "child-blur-on")
                     (backdrop-blur-gui--after-ack
                      "child-blur-on"
                      #'backdrop-blur-gui--phase-2))))))

;; Let the initial Wayland configure establish final frame dimensions first.
(run-at-time 1.0 nil #'backdrop-blur-gui--setup)
;; Hard safety ceiling so a stalled harness never leaves an orphan editor.
(run-at-time 45.0 nil (lambda () (kill-emacs 1)))

;;; backdrop-blur-gui.el ends here
