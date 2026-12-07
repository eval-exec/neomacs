;;; composition-narrow-visible-cache.el --- GNU oracle for #840 W2-2a narrowing invalidation -*- lexical-binding: t; -*-

;; GNU Emacs `autocmp_chars` (`src/composite.c:947`) calls
;; `fast_looking_at(..., limit=endpos)` bounded by `ZV`.  An end-anchored
;; composition rule (`\'`) does not match on `"cafe\u0301xyz"` when widened,
;; MUST match and invoke the rule function on `(narrow-to-region 1 6)` during
;; `(redisplay t)`, and MUST stop matching again after `(widen)`.

(defvar cnv-result
  (or (getenv "NEOMACS_NARROW_COMP_ORACLE_RESULT")
      (error "NEOMACS_NARROW_COMP_ORACLE_RESULT is unset")))

(defvar cnv-rule-calls nil)

(defun cnv-log (line)
  (write-region (concat line "\n") nil cnv-result 'append))

(defun cnv-compose-fn (gstring &optional direction)
  (let ((header (aref gstring 0)))
    (push (list (aref header 1) (length header)) cnv-rule-calls))
  (compose-gstring-for-graphic gstring direction))

(condition-case err
    (progn
      (write-region "" nil cnv-result)
      (clear-composition-cache)
      (setq composition-function-table (make-char-table nil))
      (set-char-table-range
       composition-function-table #x301
       (list (vector "[a-z]\u0301\\'" 1 'cnv-compose-fn)))
      (switch-to-buffer (get-buffer-create "*cnv-narrow-comp*"))
      (auto-composition-mode 1)
      (erase-buffer)
      (insert "cafe\u0301xyz")
      (goto-char (point-min))

      (setq cnv-rule-calls nil)
      (redisplay t)
      (cnv-log (format "wide calls=%S" (nreverse cnv-rule-calls)))

      (setq cnv-rule-calls nil)
      (narrow-to-region 1 6)
      (redisplay t)
      (cnv-log (format "narrow calls=%S" (nreverse cnv-rule-calls)))

      (setq cnv-rule-calls nil)
      (widen)
      (redisplay t)
      (cnv-log (format "rewiden calls=%S" (nreverse cnv-rule-calls))))
  (error (cnv-log (format "error %S" err))))

(kill-emacs 0)
