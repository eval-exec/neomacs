;;; soak_parallel_stress.el --- E8-P.4 stress dimensions for admitted owners -*- lexical-binding: t; -*-
;;
;; The E8-P.4 stress grid: SOAK_OWNERS owners x SOAK_MIX workload.  Every
;; round spawns the owners through `neomacs-make-parallel-thread', joins them,
;; and requires the round's id multiset to be exactly 0..N-1, so the `state='
;; result is the same invariant every other soak row compares and the Sim
;; reference is meaningful even though the creator itself is Neomacs-only.
;;
;; Mixes (each is deterministic, so the digest cannot depend on interleaving):
;;   cons  bounded allocation churn plus the shared append.  The baseline the
;;         E8-P.3 arm already covered, kept here so the grid has one column
;;         whose workload is known-good.
;;   gc    the same churn, then a full `(garbage-collect)' *inside* the owner,
;;         followed by re-inspection of the owner's own structure.  This is the
;;         collection-with-peers-running cell: it exercises the traced stop
;;         (C7) and the stop bookkeeping that the 2-owner GEN1 stall came from,
;;         and it fails loudly if an owner's rooted structure is damaged by a
;;         collection another owner triggered.
;;   call  the churn, then a small recursive Elisp computation checked against
;;         a constant table.  This is the executing-code cell: every owner runs
;;         the interpreter/JIT while peers run, exercising the admitted-call
;;         paths (C4/C5) under real allocation and polls.
;;   prin1 print-circle over a self-referential structure, checked literally
;;         ("#1=" and "#1#") -- the printer's circularity path in an owner.
;;   backtrace
;;         capture the owner's backtrace and require a non-empty list.
;;   serial
;;         a buffer mutation from an owner (a serial effect), round-tripped
;;         through `buffer-string' and compared exactly.
;;
;; Arm discipline is the same as soak_parallel_owners.el: under
;; SOAK_PARALLEL=1 every spawned owner must answer non-nil to
;; `neomacs-thread-parallel-p' or the row fails hard -- a Baton fallback must
;; not pass as N-mutator evidence.  Any other arm makes no admission claim;
;; the workload still runs and contributes its digest.

(require 'cl-lib)
(load (concat (file-name-directory (or load-file-name buffer-file-name)) "soak_common.el") nil t)

(defconst sps-secs (max 1 (string-to-number (or (getenv "SOAK_SECS") "10"))))
(defconst sps-seed (string-to-number (or (getenv "SOAK_SEED") "1")))
(defconst sps-n (max 1 (string-to-number (or (getenv "SOAK_OWNERS") "2"))))
(defconst sps-mix (or (getenv "SOAK_MIX") "cons"))
(defconst sps-parallel
  (let ((value (getenv "SOAK_PARALLEL")))
    (and value (not (string= value "0")))))
;; Expected values for the `call' mix, computed once by hand so the row does
;; not depend on the same code path it is checking.
(defconst sps-fib-table '((12 . 144) (13 . 233) (14 . 377) (15 . 610) (16 . 987)))
(defvar sps-m (make-mutex "sps-m"))
(defvar sps-seen nil)
(defvar sps-bad nil)
(defvar sps-iters 0)
(defvar sps-admitted 0)

(defun sps-rng (id salt)
  (let ((x (+ sps-seed (* 1103 (1+ id)) (* 7919 salt))))
    (mod (+ (* x 1103515245) 12345) 2147483648)))

(defun sps-fib (k)
  (if (< k 2) k (+ (sps-fib (1- k)) (sps-fib (- k 2)))))

;; The row is loaded with `-l', so an interpreted defun would never reach the
;; bytecode VM / JIT paths. Compile ONLY the workload function: `sps-body'
;; stays interpreted on purpose, because the Bug 1 shape depends on the
;; interpreted lexical environment. Fail closed if the compile did not happen.
(byte-compile 'sps-fib)
(unless (byte-code-function-p (symbol-function 'sps-fib))
  (error "soak_parallel_stress: sps-fib is not byte-compiled; the call mix would only exercise the interpreter"))
(sps-fib 12)

(defun sps-body (id)
  (let* ((spin (mod (sps-rng id 1) 3))
         (acc nil))
    (while (> spin 0) (setq spin (1- spin)))
    (dotimes (k 200)
      (setq acc (cons (cons k id) acc)))
    (unless (= (length acc) 200)
      (error "soak_parallel_stress: owner %d lost allocations" id))
    (cond
     ((string= sps-mix "cons") nil)
     ((string= sps-mix "gc")
      (garbage-collect)
      ;; C1 direction: our own structure must still be intact after a
      ;; collection -- possibly one another owner requested.
      (unless (and (= (length acc) 200)
                   (= (car (nth 199 acc)) 0)
                   (= (cdr (nth 199 acc)) id))
        (error "soak_parallel_stress: owner %d structure damaged across a collection" id)))
     ((string= sps-mix "call")
      (let* ((k (+ 12 (mod (sps-rng id 2) 5)))
             (want (cdr (assq k sps-fib-table)))
             (got (sps-fib k)))
        (unless (= got want)
          (error "soak_parallel_stress: owner %d fib(%d)=%d, expected %d" id k got want))))
     ((string= sps-mix "prin1")
      ;; print-circle over a self-referential structure (E8-P.4 plan workload).
      (let* ((obj (list id))
             (_ (setcdr obj obj))
             (text (let ((print-circle t)) (prin1-to-string obj))))
        (unless (and (stringp text)
                     (string-match-p "#1=" text)
                     (string-match-p "#1#" text))
          (error "soak_parallel_stress: owner %d print-circle produced %S" id text))))
     ((string= sps-mix "backtrace")
      ;; Frame capture in an admitted owner. `(backtrace)' only PRINTS its
      ;; frames and returns nil (same in GNU 31.1), so the list-returning
      ;; `backtrace-frames' is what can be asserted on.
      (let ((frames (backtrace-frames)))
        (unless (and (listp frames) (> (length frames) 0))
          (error "soak_parallel_stress: owner %d empty backtrace-frames %S" id frames))))
     ((string= sps-mix "serial")
      ;; A buffer mutation from an owner (a serial effect), checked exactly.
      (let ((want (concat "x" (number-to-string id))))
        (with-temp-buffer
          (insert want)
          (unless (equal (buffer-string) want)
            (error "soak_parallel_stress: owner %d buffer round-trip %S != %S"
                   id (buffer-string) want)))))
     (t
      ;; Fail closed on an unknown mix: a typo must not silently run no
      ;; workload and report a digest.
      (error "soak_parallel_stress: unknown SOAK_MIX %S (cons|gc|call|prin1|backtrace|serial)" sps-mix)))
    (with-mutex sps-m
      (setq sps-seen (cons id sps-seen)))
    id))

(soak-gc-mark "start")
(let ((deadline (+ (float-time) sps-secs))
      (start (float-time))
      (force-gc (soak-force-gc-p))
      (progress-at 0))
  (while (< (float-time) deadline)
    (setq sps-seen nil)
    (let ((ths (mapcar (lambda (i) (neomacs-make-parallel-thread
                                    (lambda () (sps-body i))
                                    "sps"))
                       (number-sequence 0 (1- sps-n)))))
      (when sps-parallel
        (let ((admitted 0))
          (dolist (th ths)
            (if (neomacs-thread-parallel-p th)
                (setq admitted (1+ admitted))
              (error
               "soak_parallel_stress: owner not admitted: neomacs-thread-parallel-p nil under SOAK_PARALLEL=1 (owners=%d mix=%s admitted-before-failure=%d)"
               sps-n sps-mix admitted)))
          (setq sps-admitted admitted)))
      (dolist (th ths)
        (thread-join th)))
    (unless (and (= (length sps-seen) sps-n)
                 (equal (sort (copy-sequence sps-seen) #'<)
                        (number-sequence 0 (1- sps-n))))
      (setq sps-bad (list :n sps-n :seen (length sps-seen))))
    (setq sps-iters (1+ sps-iters))
    (when (and force-gc (= 0 (mod sps-iters 50)))
      (setq soak-last-heap-kib (soak-heap-kib-from (garbage-collect))))
    (let ((elapsed (floor (- (float-time) start))))
      (while (>= elapsed progress-at)
        (soak-progress progress-at (and force-gc soak-last-heap-kib))
        (setq progress-at (+ progress-at 60))))))

(soak-gc-mark "end")
(princ (format "SOAK-RESULT parallel_stress_%d_%s seed=%d iters=%d state=%s n=%d seen=%d admitted=%d gcs=%d mix=%s parallel=%S bad=%S\n"
               sps-n sps-mix sps-seed sps-iters (if sps-bad "fail" "ok") sps-n
               (length (or sps-seen '())) sps-admitted
               (if (boundp 'gcs-done) (symbol-value 'gcs-done) 0)
               sps-mix sps-parallel sps-bad))
