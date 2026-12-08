;;; -*- lexical-binding: t; -*-
(require 'bytecomp)
(require 'json)

(defun np--fail (state mutex cv id err)
  ;; Error path only. Publish abort before waking a sleeping peer.
  (if mutex
      (let ((inhibit-quit t))
        (mutex-lock mutex)
        (unwind-protect
            (progn
              (unless (aref state 3) (aset state 3 (list id err)))
              (condition-notify cv t))
          (mutex-unlock mutex)))
    (unless (aref state 3) (aset state 3 (list id err))))
  (list 'error id err))

(defun np--step (state id i)
  (when (aref state 3) (error "peer aborted: %S" (aref state 3)))
  (unless (and (= (aref state 0) id)
               (= (aref state 4) (+ (* 2 i) id))
               (= (aref state (1+ id)) i))
    (error "alternation/progress mismatch: %S id=%d i=%d" state id i))
  (aset state (1+ id) (1+ i))
  (aset state 4 (1+ (aref state 4)))
  (aset state 0 (- 1 id)))

(defun np--yield-worker (state n id _mutex _cv)
  (condition-case err
      (let ((i 0) (waits 0))
        (while (< i n)
          (while (and (null (aref state 3)) (/= (aref state 0) id))
            (setq waits (1+ waits))
            (thread-yield))
          (np--step state id i)
          (setq i (1+ i))
          ;; Do not rely on one yield scheduling the peer exactly once.
          (when (< i n)
            (setq waits (1+ waits))
            (thread-yield)))
        (list 'ok id i waits))
    ((error quit) (np--fail state nil nil id err))))

(defun np--mutex-worker (state n id mutex cv)
  (condition-case err
      (progn
        (mutex-lock mutex)
        (unwind-protect
            (let ((i 0) (waits 0))
              (while (< i n)
                (while (and (null (aref state 3)) (/= (aref state 0) id))
                  (setq waits (1+ waits))
                  (condition-wait cv))
                (np--step state id i)
                (setq i (1+ i))
                ;; All shared-state writes precede notification.
                ;; Notify returns holding the same mutex; it is not a handoff promise.
                (condition-notify cv))
              (list 'ok id i waits))
          (mutex-unlock mutex)))
    ((error quit) (np--fail state mutex cv id err))))

(defun np--thunk (worker state n id mutex cv)
  ;; Lexical factory binds a separate immutable id for each closure.
  (let ((thunk (byte-compile
                (lambda () (funcall worker state n id mutex cv)))))
    (unless (byte-code-function-p thunk) (error "worker thunk is not bytecode"))
    thunk))

(defun np--run (mode n)
  (unless (and (memq mode '(yield mutex-handoff)) (integerp n) (> n 0))
    (error "invalid ping-pong mode/rounds"))
  ;; turn, count0, count1, first-error, total completed turns.
  (let* ((state (vector 0 0 0 nil 0))
         (mutex (and (eq mode 'mutex-handoff) (make-mutex "perf-ping-pong")))
         (cv (and mutex (make-condition-variable mutex "perf-ping-pong")))
         (worker (if mutex #'np--mutex-worker #'np--yield-worker))
         (a nil) (b nil) (results nil))
    (condition-case err
        (progn
          (setq a (make-thread (np--thunk worker state n 0 mutex cv) "perf-ping-0"))
          (setq b (make-thread (np--thunk worker state n 1 mutex cv) "perf-ping-1"))
          ;; Main only joins; it is not a ping-pong participant or polling loop.
          (setq results (list (thread-join a) (thread-join b)))
          (unless (and (not (eq a b))
                       (not (thread-live-p a)) (not (thread-live-p b))
                       (null (aref state 3)) (= (aref state 0) 0)
                       (= (aref state 1) n) (= (aref state 2) n)
                       (= (aref state 4) (* 2 n))
                       (equal (mapcar (lambda (r) (list (nth 0 r) (nth 1 r) (nth 2 r))) results)
                              (list (list 'ok 0 n) (list 'ok 1 n)))
                       (integerp (nth 3 (car results))) (>= (nth 3 (car results)) 0)
                       (integerp (nth 3 (cadr results))) (>= (nth 3 (cadr results)) 0))
            (error "invalid final ping-pong state: %S %S" state results))
          ;; Fixture JSON envelope can expose these fixed validated values.
          (list :mode mode :rounds-per-thread n :completed-turns (aref state 4)
                :counts (vector (aref state 1) (aref state 2)) :final-turn (aref state 0)
                :sequence (aref state 4) :workers results
                :joined t :distinct (not (eq a b))
                :live (vector (thread-live-p a) (thread-live-p b))
                :thunks-compiled t :errors nil))
      ((error quit)
       ;; Includes partial startup. Wake a peer before propagating fixture failure.
       (np--fail state mutex cv -1 err)
       (dolist (th (list a b))
         (when (and th (thread-live-p th)) (thread-signal th 'quit nil)))
       (signal (car err) (cdr err))))))

;; N counts turns PER WORKER; there are exactly 2*N logical turns.
(let* ((scenario "green-thread-mutex-handoff-ping-pong")
       (mode 'mutex-handoff)
       (n (string-to-number (or (getenv "NEOMACS_PERF_ITERATIONS") "0")))
       (result nil) (helpers-compiled nil) (wall-us 0)
       (status "error") (error-message nil) (exit-code 2))
  (condition-case err
      (progn
        (unless (and (equal scenario (getenv "NEOMACS_PERF_SCENARIO_ID"))
                     (integerp n) (> n 0))
          (error "Invalid ping-pong request identity or iterations"))
        (dolist (name '(np--fail np--step np--yield-worker np--mutex-worker np--thunk np--run))
          (byte-compile name)
          (unless (byte-code-function-p (symbol-function name))
            (error "ping-pong helper did not compile: %S" name)))
        (setq helpers-compiled t)
        (let ((wall-start (float-time)))
          (setq result (np--run mode n)
                wall-us (round (* 1000000 (- (float-time) wall-start)))))
        (setq status "ok" exit-code 0))
    ((error quit) (setq error-message (error-message-string err))))
  (with-temp-file (getenv "NEOMACS_PERF_RESULT")
    (insert
     (json-serialize
      `((schema_version . 1) (scenario . ,scenario) (variant . ,(symbol-name mode))
        (status . ,status) (error . ,error-message) (iterations . ,n)
        (elapsed_wall_us . ,wall-us)
        (completed_operations . ,(or (plist-get result :completed-turns) 0))
        (counts . ,(or (plist-get result :counts) [0 0]))
        (sequence . ,(or (plist-get result :sequence) 0))
        (final_turn . ,(or (plist-get result :final-turn) 0))
        (helpers_compiled . ,(if helpers-compiled t :json-false))
        (thunks_compiled . ,(if (plist-get result :thunks-compiled) t :json-false))
        (workers_joined . ,(if (plist-get result :joined) t :json-false))
        (workers_distinct . ,(if (plist-get result :distinct) t :json-false))
        (workers_live . ,(vconcat
                         (mapcar (lambda (live) (if live t :json-false))
                                 (or (plist-get result :live) [nil nil]))))
        (workers . ,(vconcat
                     (mapcar
                      (lambda (id)
                        (let ((worker (nth id (plist-get result :workers))))
                          `((id . ,(if worker (nth 1 worker) id))
                            (status . ,(if worker (symbol-name (car worker)) "error"))
                            (completed . ,(if worker (nth 2 worker) 0))
                            (wait_calls . ,(if worker (nth 3 worker) 0))
                            (error . ,(and (null worker) error-message)))))
                      '(0 1)))))
      :false-object :json-false :null-object nil)))
  (write-region "done\n" nil (getenv "SENTINEL") nil 'silent)
  (kill-emacs exit-code))
