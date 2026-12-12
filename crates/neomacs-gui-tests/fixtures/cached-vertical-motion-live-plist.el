;;; cached-vertical-motion-live-plist.el --- Live plist changes after a warm query -*- lexical-binding: t; -*-

(switch-to-buffer (get-buffer-create "*probe-a*"))
(erase-buffer)
(insert "aa\nbb\ncc\ndd\n")
(setq-local buffer-invisibility-spec t)
(goto-char 1)
(redisplay t)
(put-text-property 4 7 'probe t)

;; Keep the two warm call sites in the repro. Repeating a single site in
;; dotimes exercises the same Lisp results with different cache admission.
(let ((results
       (if (equal (getenv "NEOMACS_LIVE_PLIST_MOTION_CASE") "dotimes")
           (let (warm)
             (dotimes (_ 2)
               (push (save-excursion (goto-char 1) (list (vertical-motion 2) (point)))
                     warm))
             (setcar (text-properties-at 4) 'invisible)
             (list (cadr warm) (car warm)
                   (save-excursion (goto-char 1) (list (vertical-motion 2) (point)))
                   (invisible-p 4)))
         (let* ((w1 (save-excursion (goto-char 1) (list (vertical-motion 2) (point))))
                (w2 (save-excursion (goto-char 1) (list (vertical-motion 2) (point)))))
           (setcar (text-properties-at 4) 'invisible)
           (list w1 w2 (save-excursion (goto-char 1) (list (vertical-motion 2) (point)))
                 (invisible-p 4))))))
  (with-temp-file (getenv "NEOMACS_MOTION_SNAPSHOT_ADMISSION_RESULT")
    (prin1 results (current-buffer))
    (terpri (current-buffer))))
(kill-emacs 0)
