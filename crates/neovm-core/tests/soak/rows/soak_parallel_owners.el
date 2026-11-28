;;; soak_parallel_owners.el --- E8-P.3 soak: N admitted parallel owners -*- lexical-binding: t; -*-
;;
;; The N-mutator arm of the P11 soak.  Every round spawns SOAK_OWNERS threads
;; through `neomacs-make-parallel-thread', the only creator that asks for
;; parallel admission (`runtime/threads/opt_in.rs'), each does a bounded cons
;; churn, records its id in a shared list under a mutex, and returns the id;
;; the round joins all of them and checks the multiset of ids is exactly
;; 0..N-1.  Rounds repeat until SOAK_SECS elapse.
;;
;; Arm independence, which is what makes the digest comparable:
;;   - under the `sim' reference arm the creator is refused (GenerationalDisabled
;;     / Unavailable) and falls back to `make-thread', which in Sim runs the
;;     body inline, so the same ids still reach the shared list;
;;   - under `green' it is admitted whenever the world is Green and GEN1 is on;
;;   - under `parallel' it MUST be admitted, and the row asserts that.
;;
;; The assertion is the load-bearing part (`E8-P` ruling #17075): a silent
;; Baton fallback would still produce a passing digest, so the arm would record
;; a serial run and call it N-mutator evidence.  With SOAK_PARALLEL=1 every
;; spawned owner must answer non-nil to `neomacs-thread-parallel-p', and a nil
;; is a hard row error, not a receipt column.  `admitted=<k>' is printed as a
;; diagnostic so the receipt shows what actually happened even when the row
;; passes.

(require 'cl-lib)
(load (concat (file-name-directory (or load-file-name buffer-file-name)) "soak_common.el") nil t)

(defconst spo-secs (max 1 (string-to-number (or (getenv "SOAK_SECS") "10"))))
(defconst spo-seed (string-to-number (or (getenv "SOAK_SEED") "1")))
(defconst spo-n (max 1 (string-to-number (or (getenv "SOAK_OWNERS") "2"))))
(defconst spo-parallel
  (let ((value (getenv "SOAK_PARALLEL")))
    (and value (not (string= value "0")))))
(defvar spo-m (make-mutex "spo-m"))
(defvar spo-seen nil)
(defvar spo-bad nil)
(defvar spo-iters 0)
(defvar spo-admitted 0)

(defun spo-body (id)
  ;; Per-owner bounded churn: enough allocation that a collection has something
  ;; to do, no shared state outside the mutex below, and a deterministic result
  ;; so the digest cannot depend on the interleaving.
  (let* ((rng (+ spo-seed (* 1103 (1+ id))))
         (rng (mod (+ (* rng 1103515245) 12345) 2147483648))
         (spin (mod rng 3))
         (acc nil))
    (while (> spin 0) (setq spin (1- spin)))
    (dotimes (k 200)
      (setq acc (cons (cons k id) acc)))
    (unless (= (length acc) 200)
      (error "soak_parallel_owners: owner %d lost allocations" id))
    (with-mutex spo-m
      (setq spo-seen (cons id spo-seen)))
    id))

(soak-gc-mark "start")
(let ((deadline (+ (float-time) spo-secs))
      (start (float-time))
      (force-gc (soak-force-gc-p))
      (progress-at 0))
  (while (< (float-time) deadline)
    (setq spo-seen nil)
    (let ((ths (mapcar (lambda (i) (neomacs-make-parallel-thread
                                    (lambda () (spo-body i))
                                    "spo"))
                       (number-sequence 0 (1- spo-n)))))
      (when spo-parallel
        (let ((admitted 0))
          (dolist (th ths)
            (if (neomacs-thread-parallel-p th)
                (setq admitted (1+ admitted))
              ;; Hard row: a Baton fallback under the parallel arm is not
              ;; N-mutator evidence and must not pass as any digest.
              (error
               "soak_parallel_owners: owner not admitted: neomacs-thread-parallel-p nil under SOAK_PARALLEL=1 (owners=%d admitted-before-failure=%d)"
               spo-n admitted)))
          (setq spo-admitted admitted)))
      (dolist (th ths)
        (thread-join th)))
    (unless (and (= (length spo-seen) spo-n)
                 (equal (sort (copy-sequence spo-seen) #'<)
                        (number-sequence 0 (1- spo-n))))
      (setq spo-bad (list :n spo-n :seen (length spo-seen))))
    (setq spo-iters (1+ spo-iters))
    ;; Forced-GC arm (SOAK_FORCE_GC=1): one full `(garbage-collect)' every 50
    ;; rounds, the same classification probe every soak row uses.
    (when (and force-gc (= 0 (mod spo-iters 50)))
      (setq soak-last-heap-kib (soak-heap-kib-from (garbage-collect))))
    ;; One receipt mark per minute: gcs-done, allocation counters, and the
    ;; non-forcing heap census, so RSS growth can be attributed to a heap.
    (let ((elapsed (floor (- (float-time) start))))
      (while (>= elapsed progress-at)
        (soak-progress progress-at (and force-gc soak-last-heap-kib))
        (setq progress-at (+ progress-at 60))))))

(soak-gc-mark "end")
(princ (format "SOAK-RESULT parallel_owners_%d seed=%d iters=%d state=%s n=%d seen=%d admitted=%d parallel=%S bad=%S\n"
               spo-n spo-seed spo-iters (if spo-bad "fail" "ok") spo-n
               (length (or spo-seen '())) spo-admitted spo-parallel spo-bad))
