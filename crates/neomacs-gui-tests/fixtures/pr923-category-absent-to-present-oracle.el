;;; pr923-category-absent-to-present-oracle.el --- Absent->present category invalidation -*- lexical-binding: t -*-
;;;
;;; Guard row for PR #923: a buffer with 256 one-char `syntax-table' runs has
;;; `category' absent. After warming layout and a `pos-visible-in-window-p'
;;; query, `(put-text-property 1 5 'category 'guard-cat)' alone (with
;;; `(put 'guard-cat 'face '(:height 200))') must invalidate both the retained
;;; display matrix and the query cache, producing the same row 0 height and
;;; position metrics as a fresh buffer with the category from the start.
(setq inhibit-startup-screen t)
(select-frame (make-frame '((width . 80) (height . 24))))

(defun pr923--init-buffer (name with-category)
  (let ((buf (get-buffer-create name)))
    (with-current-buffer buf
      (erase-buffer)
      (setq-local mode-line-format nil)
      (insert (make-string 256 ?x) "\n")
      (dotimes (i 256)
        (put-text-property (1+ i) (+ i 2) 'syntax-table
                           (if (zerop (% i 2)) '(2) '(1))))
      (put 'guard-cat 'face '(:height 200))
      (when with-category
        (put-text-property 1 5 'category 'guard-cat))
      (goto-char 1))
    buf))

(switch-to-buffer (pr923--init-buffer "*pr923-cat-inc*" nil))
(redisplay)
(let ((before-h (car (window-line-height 0)))
      (before-pos (pos-visible-in-window-p 2 nil t)))
  ;; Warm pass (no buffer change)
  (redisplay)
  (pos-visible-in-window-p 2 nil t)
  ;; Absent -> present transition via put-text-property alone
  (put-text-property 1 5 'category 'guard-cat)
  (redisplay)
  (let ((after-h (car (window-line-height 0)))
        (after-pos (pos-visible-in-window-p 2 nil t)))
    (switch-to-buffer (pr923--init-buffer "*pr923-cat-fresh*" t))
    (redisplay)
    (let ((fresh-h (car (window-line-height 0)))
          (fresh-pos (pos-visible-in-window-p 2 nil t)))
      (princ (format "PR923-GUARD before-h=%d after-h=%d fresh-h=%d before-pos=%S after-pos=%S fresh-pos=%S\n"
                     before-h after-h fresh-h before-pos after-pos fresh-pos)
             'external-debugging-output))))
(kill-emacs 0)
