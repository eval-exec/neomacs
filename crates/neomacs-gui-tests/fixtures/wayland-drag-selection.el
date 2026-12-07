;;; wayland-drag-selection.el --- Count-based Wayland drag coalescing regression fixture -*- lexical-binding: t; -*-

(require 'json)

(setq inhibit-startup-screen t
      select-active-regions t
      mouse-fine-grained-tracking nil
      native-comp-jit-compilation nil
      native-comp-enable-subr-trampolines nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)
(transient-mark-mode 1)
(global-hl-line-mode 1)
(show-paren-mode 1)

(defvar drag-test-ready (getenv "NEOMACS_DRAG_TEST_READY"))
(defvar drag-test-pressed (getenv "NEOMACS_DRAG_TEST_PRESSED"))
(defvar drag-test-pointer (getenv "NEOMACS_DRAG_TEST_POINTER"))
(defvar drag-test-out (getenv "NEOMACS_DRAG_TEST_OUT"))
(defvar drag-test-move-count 0)
(defvar drag-test-redisplay-count 0)
(defvar drag-test-selection-count 0)
(defvar drag-test-start-x 120)
(defvar drag-test-start-y 40)
(defvar drag-test-end-x 620)
(defvar drag-test-end-y 540)
(defvar drag-test-active nil)
(defvar drag-test-paint-request (getenv "NEOMACS_DRAG_TEST_PAINT_REQUEST"))
(defvar drag-test-paint-ack (getenv "NEOMACS_DRAG_TEST_PAINT_ACK"))
(defvar drag-test-final-state nil)
(defvar drag-test-final-redisplay nil)

(defun drag-test-state ()
  (list (point) (mark t) (and (use-region-p) t)))

(defun drag-test-glyph-box (pos)
  "Return POS's glyph rectangle in frame pixels for independent readback."
  (let* ((posn (posn-at-point pos))
         (xy (posn-x-y posn))
         (size (posn-object-width-height posn))
         (edges (window-inside-pixel-edges)))
    (vector (+ (nth 0 edges) (car xy))
            (+ (nth 1 edges) (cdr xy))
            (car size) (cdr size))))

(defun drag-test-await-paint-ack ()
  ;; The driver acknowledges actual pixels.  A timer only services the
  ;; handshake; neither elapsed time nor a forced redisplay proves painting.
  (if (file-exists-p drag-test-paint-ack)
      (kill-emacs 0)
    (run-at-time 0.02 nil #'drag-test-await-paint-ack)))

(defun drag-test-note-redisplay (_)
  (when drag-test-active
    (setq drag-test-redisplay-count (1+ drag-test-redisplay-count))
    (when (and drag-test-final-state
               (equal drag-test-final-state (drag-test-state)))
      ;; Stop counting when the final state enters natural redisplay, after
      ;; the last delivered motion.  The driver still has to observe its
      ;; cursor, both region boundaries and the fresh witness pixels.
      (setq drag-test-final-redisplay
            (vconcat drag-test-final-state (list drag-test-move-count))
            drag-test-active nil)
      (drag-test-write-result)
      (let ((tmp (concat drag-test-paint-request ".tmp"))
            (boxes `((cursor . ,(drag-test-glyph-box (point)))
                     (region_end . ,(drag-test-glyph-box (1- (point))))
                     (region_start . ,(drag-test-glyph-box (mark t)))
                     (before_region . ,(drag-test-glyph-box (1- (mark t))))
                     (witness . ,(drag-test-glyph-box (1+ (point)))))))
        (with-temp-file tmp
          (insert (json-encode boxes)))
        (rename-file tmp drag-test-paint-request t))
      ;; Arm acknowledgement polling only after natural redisplay starts;
      ;; a handshake timer must not manufacture the final redisplay.
      (drag-test-await-paint-ack))))

(defun drag-test-cell-changes ()
  "How many times the glyph cell under the drag path changes.
The test sweeps 300 steps from the start to the end point.  GNU reports a
`mouse-movement' only when the pointer leaves the glyph it was last over
(`x_note_mouse_movement', xterm.c), so this is an upper bound on its moves."
  (let ((last nil) (changes 0))
    (dotimes (i 301)
      (let* ((x (+ drag-test-start-x (/ (* (- drag-test-end-x drag-test-start-x) i) 300)))
             (y (+ drag-test-start-y (/ (* (- drag-test-end-y drag-test-start-y) i) 300)))
             (posn (posn-at-x-y x y (selected-frame)))
             (cell (and posn (cons (posn-window posn) (posn-col-row posn)))))
        (unless (equal cell last)
          (setq changes (1+ changes) last cell))))
    changes))

(defun drag-test-write-result ()
  (when drag-test-out
    (let* ((final-pt (point))
           (final-mk (and (mark t) (mark t)))
           (region-active (if (use-region-p) t :json-false))
           (start-posn (posn-at-x-y drag-test-start-x drag-test-start-y (selected-frame)))
           (end-posn (posn-at-x-y drag-test-end-x drag-test-end-y (selected-frame)))
           (expected-start (and start-posn (posn-point start-posn)))
           (expected-end (and end-posn (posn-point end-posn)))
           (tmp (concat drag-test-out ".tmp")))
      (with-temp-file tmp
        (insert (json-encode
                 `((move_count . ,drag-test-move-count)
                   (cell_changes . ,(drag-test-cell-changes))
                   (redisplay_count . ,drag-test-redisplay-count)
                   (selection_count . ,drag-test-selection-count)
                   (final_redisplay . ,(or drag-test-final-redisplay :json-null))
                   (final_pt . ,final-pt)
                   (final_mk . ,final-mk)
                   (expected_start . ,expected-start)
                   (expected_end . ,expected-end)
                   (region_active . ,region-active)))))
      (rename-file tmp drag-test-out t))))

(defun drag-test-await-pointer ()
  "Report once this frame has received the pointer at the drag start.
The compositor delivers a button to the surface under the pointer, so a
press sent before the frame has the pointer reaches no client.  This
waits on the editor's own record of the pointer, not on a delay."
  (let ((pos (mouse-pixel-position)))
    (if (and (eq (car pos) (selected-frame))
             (eql (cadr pos) drag-test-start-x)
             (eql (cddr pos) drag-test-start-y))
        (let ((tmp (concat drag-test-pointer ".tmp")))
          (with-temp-file tmp
            (insert (json-encode `((x . ,(cadr pos)) (y . ,(cddr pos))))))
          (rename-file tmp drag-test-pointer t))
      (run-at-time 0.02 nil #'drag-test-await-pointer))))

(defun drag-test-setup ()
  (let ((buf (get-buffer-create "*wayland-drag-test*")))
    (switch-to-buffer buf)
    (emacs-lisp-mode)
    (display-line-numbers-mode 1)
    (erase-buffer)
    (dotimes (i 250)
      (insert (format ";; Line %03d: Wayland drag selection coalescing regression fixture\n(defun drag-fixture-fn-%03d (a b)\n  (let ((sum (+ a b %d)))\n    (when (> sum 0) (message \"sum=%%d\" sum))))\n"
                      i i i)))
    (font-lock-ensure)
    (goto-char (point-min))
    (when drag-test-paint-request
      (set-face-attribute 'default nil :background "#ffffff")
      (set-face-attribute 'hl-line nil :background "#ffffff")
      ;; Keep `show-paren-mode' running its overlay work without painting
      ;; turquoise over `region_end' when `show-paren-delay' (0.125 s) fires
      ;; before readback under CPU load (`show-paren-priority' 1000 > region).
      (set-face-attribute 'show-paren-match nil
                          :background 'unspecified :foreground 'unspecified)
      (set-face-attribute 'region nil :background "#3949ab" :foreground "#ffffff")
      (set-cursor-color "#e63946"))
    (add-hook 'pre-redisplay-functions
              #'drag-test-note-redisplay
              nil t)
    ;; Small deterministic per-command work (simulating Doom/Evil hooks) so
    ;; queued pointer bursts accumulate if coalescing regresses.
    (add-hook 'post-command-hook
              (lambda ()
                (when drag-test-active
                  (let ((acc 0))
                    (dotimes (k 8000)
                      (setq acc (+ acc k)))
                    acc)))
              nil t)
    (advice-add 'gui-set-selection :before
                (lambda (&rest _)
                  (when drag-test-active
                    (setq drag-test-selection-count (1+ drag-test-selection-count)))))
    (advice-add 'mouse-drag-region :before
                (lambda (&rest _)
                  (setq drag-test-active t
                        drag-test-move-count 0
                        drag-test-redisplay-count 0
                        drag-test-selection-count 0)
                  (when drag-test-pressed
                    (let ((tmp (concat drag-test-pressed ".tmp")))
                      (with-temp-file tmp
                        (insert (json-encode `((pt . ,(point))))))
                      (rename-file tmp drag-test-pressed t)))))
    (advice-add 'mouse--drag-set-mark-and-point :before
                (lambda (&rest _)
                  (when drag-test-active
                    (setq drag-test-move-count (1+ drag-test-move-count)))))
    (advice-add 'mouse-set-region :after
                (lambda (&rest _)
                  (if drag-test-paint-request
                      (let ((witness (make-overlay (1+ (point)) (+ 2 (point)))))
                        ;; This color occurs nowhere before release, and
                        ;; differs from the default, region and cursor.
                        (overlay-put witness 'face '(:background "#00c85a"))
                        (setq drag-test-final-state (drag-test-state)))
                    (setq drag-test-active nil)
                    (drag-test-write-result)
                    (run-at-time 0.05 nil (lambda () (kill-emacs 0))))))
    (redisplay t)
    (when drag-test-ready
      (let ((tmp (concat drag-test-ready ".tmp")))
        (with-temp-file tmp
          (insert (json-encode `((pid . ,(emacs-pid))
                                 (width . ,(frame-pixel-width))
                                 (height . ,(frame-pixel-height))))))
        (rename-file tmp drag-test-ready t)))
    (when drag-test-pointer
      (drag-test-await-pointer))))

(run-at-time 0.2 nil #'drag-test-setup)
(run-at-time 30 nil (lambda () (drag-test-write-result) (kill-emacs 1)))
