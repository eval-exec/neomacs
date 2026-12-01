;;; soak_parallel_refusal.el --- GEN0 must REFUSE parallel admission, cleanly -*- lexical-binding: t; -*-
;;
;; The negative-refusal half of the N-mutator qualification (E8-P ruling
;; #17075). Under a GEN0 world `admit_parallel` returns
;; `NMutatorEntryError::GenerationalDisabled` and the creator falls back to an
;; ordinary Baton thread. That refusal must be TOTAL and CLEAN:
;;
;;   * `neomacs-thread-parallel-p` is nil for EVERY spawned owner (a partial
;;     admission -- some owners parallel, some not -- would be the dangerous
;;     outcome, so the assertion is an exact count, not "at least one refused");
;;   * the bodies still run and join normally: the fallback is a working Baton
;;     thread, not a dropped one;
;;   * the round's id multiset is exactly 0..N-1, so the state= digest is the
;;     same as the sim reference and this row compares like any other.
;;
;; Arm discipline: the run is evidence for exactly one claim per arm, and the
;; row only asserts what its arm can support.
;;   - `SOAK_ARM=gen0`   (NEOVM_GC_GENERATIONAL=0): every owner must be refused.
;;   - `SOAK_ARM=parallel` (SOAK_PARALLEL=1): every owner must be admitted.
;;   - any other arm: no admission claim is made here; the row just runs the
;;     work and contributes its digest, so a GEN0 result can never be counted
;;     as parallel-owner evidence.

(require 'cl-lib)
(load (concat (file-name-directory (or load-file-name buffer-file-name)) "soak_common.el") nil t)

(defconst spr-secs (max 1 (string-to-number (or (getenv "SOAK_SECS") "10"))))
(defconst spr-seed (string-to-number (or (getenv "SOAK_SEED") "1")))
(defconst spr-n (max 1 (string-to-number (or (getenv "SOAK_OWNERS") "2"))))
(defconst spr-gen0 (equal (getenv "NEOVM_GC_GENERATIONAL") "0"))
(defconst spr-parallel
  (let ((value (getenv "SOAK_PARALLEL")))
    (and value (not (string= value "0")))))
(defvar spr-m (make-mutex "spr-m"))
(defvar spr-seen nil)
(defvar spr-bad nil)
(defvar spr-iters 0)
(defvar spr-admitted 0)

(defun spr-body (id)
  (let ((acc nil))
    (dotimes (k 100)
      (setq acc (cons (cons k id) acc)))
    (with-mutex spr-m
      (setq spr-seen (cons id spr-seen)))
    id))

(soak-gc-mark "start")
(let ((deadline (+ (float-time) spr-secs))
      (start (float-time))
      (force-gc (soak-force-gc-p))
      (progress-at 0))
  (while (< (float-time) deadline)
    (setq spr-seen nil)
    (let ((ths (mapcar (lambda (i) (neomacs-make-parallel-thread
                                    (lambda () (spr-body i))
                                    "spr"))
                       (number-sequence 0 (1- spr-n)))))
      (let ((admitted 0))
        (dolist (th ths)
          (when (neomacs-thread-parallel-p th)
            (setq admitted (1+ admitted))))
        (setq spr-admitted admitted)
        (when spr-gen0
          (unless (= admitted 0)
            (error
             "soak_parallel_refusal: GEN0 admitted %d of %d owners; a partial or total admission under GenerationalDisabled must never happen"
             admitted spr-n)))
        (when spr-parallel
          (unless (= admitted spr-n)
            (error
             "soak_parallel_refusal: parallel arm admitted %d of %d owners; GEN1 must admit every owner"
             admitted spr-n))))
      (dolist (th ths)
        (thread-join th)))
    (unless (and (= (length spr-seen) spr-n)
                 (equal (sort (copy-sequence spr-seen) #'<)
                        (number-sequence 0 (1- spr-n))))
      (setq spr-bad (list :n spr-n :seen (length spr-seen))))
    (setq spr-iters (1+ spr-iters))
    (when (and force-gc (= 0 (mod spr-iters 50)))
      (setq soak-last-heap-kib (soak-heap-kib-from (garbage-collect))))
    (let ((elapsed (floor (- (float-time) start))))
      (while (>= elapsed progress-at)
        (soak-progress progress-at (and force-gc soak-last-heap-kib))
        (setq progress-at (+ progress-at 60))))))

(soak-gc-mark "end")
(princ (format "SOAK-RESULT parallel_refusal_%d seed=%d iters=%d state=%s n=%d seen=%d admitted=%d gen0=%S parallel=%S bad=%S\n"
               spr-n spr-seed spr-iters (if spr-bad "fail" "ok") spr-n
               (length (or spr-seen '())) spr-admitted spr-gen0 spr-parallel spr-bad))
