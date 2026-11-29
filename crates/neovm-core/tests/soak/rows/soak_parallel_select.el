;;; soak_parallel_select.el --- E8-P soak: parallel owners in sleep-for / accept-process-output -*- lexical-binding: t; -*-
;;
;; Task #222 / E8-P qualification row: exercises admitted parallel owners
;; (`neomacs-make-parallel-thread') parking through `Wait::ParallelSelect' via
;; `(sleep-for 0.001)' (SOAK_KIND=sleep) and `(accept-process-output nil 0.001)'
;; (SOAK_KIND=accept) while Main stays actively runnable.
;;
;; Arm independence (making the `state=' digest comparable across arms):
;;   - under `sim' the opt-in creator falls back to Sim threading and produces
;;     the exact same `state=ok' multiset digest;
;;   - under `parallel' / `parallelverify' (`SOAK_PARALLEL=1'), every spawned
;;     owner MUST answer non-nil to `neomacs-thread-parallel-p' or the row
;;     hard-errors (never passing a Baton fallback as parallel evidence).

(require 'cl-lib)
(load (concat (file-name-directory (or load-file-name buffer-file-name)) "soak_common.el") nil t)

(defconst sps-secs (max 1 (string-to-number (or (getenv "SOAK_SECS") "10"))))
(defconst sps-seed (string-to-number (or (getenv "SOAK_SEED") "1")))
(defconst sps-n (max 1 (string-to-number (or (getenv "SOAK_OWNERS") "2"))))
(defconst sps-kind (or (getenv "SOAK_KIND") "sleep"))
(defconst sps-parallel
  (let ((value (getenv "SOAK_PARALLEL")))
    (and value (not (string= value "0")))))

(defvar sps-m (make-mutex "sps-m"))
(defvar sps-seen nil)
(defvar sps-done 0)
(defvar sps-bad nil)
(defvar sps-iters 0)
(defvar sps-admitted 0)
(defvar sps-main-ticks 0)

(defun sps-body (id)
  ;; Hold live local Lisp allocations across the select-wait park so GC
  ;; (and `parallelverify' generational verification) exercises rooted stack
  ;; transport across `ParkWait::Select'.
  (let ((acc nil))
    (dotimes (k 64)
      (setq acc (cons (cons k id) acc)))
    (cond
     ((string= sps-kind "sleep")
      (sleep-for 0.001))
     ((string= sps-kind "accept")
      (accept-process-output nil 0.001))
     (t
      (error "soak_parallel_select: unknown SOAK_KIND=%S" sps-kind)))
    (unless (and (= (length acc) 64)
                 (equal (car acc) (cons 63 id)))
      (error "soak_parallel_select: owner %d lost allocations across %s" id sps-kind))
    (with-mutex sps-m
      (setq sps-seen (cons id sps-seen)
            sps-done (1+ sps-done)))
    id))

(soak-gc-mark "start")
(let ((deadline (+ (float-time) sps-secs))
      (start (float-time))
      (force-gc (soak-force-gc-p))
      (progress-at 0))
  (while (< (float-time) deadline)
    (setq sps-seen nil
          sps-done 0)
    (let ((ths (mapcar (lambda (i)
                         (neomacs-make-parallel-thread
                          (lambda () (sps-body i))
                          (format "sps-%s" sps-kind)))
                       (number-sequence 0 (1- sps-n)))))
      (when sps-parallel
        (let ((admitted 0))
          (dolist (th ths)
            (if (neomacs-thread-parallel-p th)
                (setq admitted (1+ admitted))
              (error
               "soak_parallel_select: owner not admitted: neomacs-thread-parallel-p nil under SOAK_PARALLEL=1 (kind=%s owners=%d admitted-before-failure=%d)"
               sps-kind sps-n admitted)))
          (setq sps-admitted admitted)))
      ;; Keep Main actively runnable (allocating + yielding) while parallel
      ;; owners park in `sleep-for' / `accept-process-output'. Bounded so the
      ;; single-threaded `sim' reference arm advances through `thread-join'
      ;; cleanly rather than spinning forever on Sim's sleep blocker.
      (let ((main-work nil)
            (spins 0))
        (while (and (< sps-done sps-n) (< spins 64))
          (setq main-work (cons sps-main-ticks main-work)
                sps-main-ticks (1+ sps-main-ticks)
                spins (1+ spins))
          (when (> (length main-work) 32)
            (setq main-work nil))
          (thread-yield)))
      (dolist (th ths)
        (thread-join th)))
    (unless (and (= (length sps-seen) sps-n)
                 (equal (sort (copy-sequence sps-seen) #'<)
                        (number-sequence 0 (1- sps-n))))
      (setq sps-bad (list :kind sps-kind :n sps-n :seen (length sps-seen))))
    (setq sps-iters (1+ sps-iters))
    (when (and force-gc (= 0 (mod sps-iters 25)))
      (setq soak-last-heap-kib (soak-heap-kib-from (garbage-collect))))
    (let ((elapsed (floor (- (float-time) start))))
      (while (>= elapsed progress-at)
        (soak-progress progress-at (and force-gc soak-last-heap-kib))
        (setq progress-at (+ progress-at 60))))))

(soak-gc-mark "end")
(princ (format "SOAK-RESULT parallel_select_%s seed=%d iters=%d state=%s n=%d seen=%d admitted=%d main_ticks=%d parallel=%S bad=%S\n"
               sps-kind sps-seed sps-iters (if sps-bad "fail" "ok") sps-n
               (length (or sps-seen '())) sps-admitted sps-main-ticks sps-parallel sps-bad))
