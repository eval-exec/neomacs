;;; box-parser-parity.el --- Face :box parser parity probe vs GNU 31.1 -*- lexical-binding: t; -*-

;; Measures `(car (window-line-height idx))` deltas relative to an unboxed base
;; line for named-face inheritance (`:box nil` vs unspecified) and inline face
;; `:box` specs (`0`, floats, unknown symbols, improper plists, and invalid
;; overrides after a valid `:box`).
;;
;; Output record format:
;;   BOX-PARITY LABEL DELTA

(defun neo-bp-emit (line)
  "Write LINE to stderr, then append it to NEOMACS_COMMIT_RESULT_FILE."
  (princ (concat line "\n") 'external-debugging-output)
  (let ((result-file (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (unless result-file (error "NEOMACS_COMMIT_RESULT_FILE is unset"))
    (let ((coding-system-for-write 'utf-8-unix)
          (create-lockfiles nil))
      (write-region (concat line "\n") nil result-file 'append 'silent))))

(defun neo-bp-fail (err)
  "Report ERR and terminate cleanly with exit status 1."
  (ignore-errors (neo-bp-emit (format "COMMIT-EDITING-FAIL %S" err)))
  (kill-emacs 1))

(defun neo-bp-run ()
  "Populate the probe buffer, redisplay, and emit each row's height delta."
  (condition-case err
      (progn
        (setq create-lockfiles nil)
        (switch-to-buffer (get-buffer-create "*box-parser-parity*"))
        (erase-buffer)
        (make-face 'neomacs-bp-parent)
        (set-face-attribute 'neomacs-bp-parent nil :box 4)
        (make-face 'neomacs-bp-child-nil)
        (set-face-attribute 'neomacs-bp-child-nil nil
                            :inherit 'neomacs-bp-parent :box nil)
        (make-face 'neomacs-bp-child-unspec)
        (set-face-attribute 'neomacs-bp-child-unspec nil
                            :inherit 'neomacs-bp-parent)
        (let ((cases
               (list
                (cons "base" nil)
                (cons "parent" 'neomacs-bp-parent)
                (cons "child-nil" 'neomacs-bp-child-nil)
                (cons "child-unspec" 'neomacs-bp-child-unspec)
                (cons "inline-nil-over-parent" '((:box nil) neomacs-bp-parent))
                (cons "inline-0-over-parent" '((:box 0) neomacs-bp-parent))
                (cons "inline-float-over-parent" '((:box 1.5) neomacs-bp-parent))
                (cons "inline-sym-over-parent" '((:box bogus) neomacs-bp-parent))
                (cons "inline-float-plain" '(:box 1.5))
                (cons "inline-sym-plain" '(:box bogus))
                (cons "inline-improper"
                      (list :box (cons :line-width (cons 4 'bogus))))
                (cons "inline-4-then-0" '(:box 4 :box 0))
                (cons "inline-4-then-float" '(:box 4 :box 1.5)))))
          (dolist (entry cases)
            (insert (if (cdr entry)
                        (propertize (car entry) 'face (cdr entry))
                      (car entry))
                    "\n"))
          (goto-char (point-min))
          (redisplay t)
          (let ((base (car (window-line-height 0)))
                (idx 0))
            (unless (integerp base)
              (error "Expected integer base window-line-height, got %S" base))
            (dolist (entry cases)
              (let ((h (car (window-line-height idx))))
                (unless (integerp h)
                  (error "Expected integer line height for %s, got %S"
                         (car entry) h))
                (neo-bp-emit (format "BOX-PARITY %s %d" (car entry) (- h base))))
              (setq idx (1+ idx)))))
        (neo-bp-emit "COMMIT-EDITING-PASS")
        (kill-emacs 0))
    (error (neo-bp-fail err))))

(add-hook 'window-setup-hook #'neo-bp-run)
