;;; audit-hot-path.el --- diagnostic rows for three measured hot paths -*- lexical-binding: t; -*-
;; These rows surface known costs. They check only behavior both editors share,
;; so a slow Neomacs run still publishes timings. Setup stays outside sampling.
(require 'bytecomp)
(require 'json)

(defconst neomacs-perf-audit--file-buffer-count 800)
(defconst neomacs-perf-audit--ascii-line-bytes 3200)

(defvar neomacs-perf-audit--profile-gate-process nil)
(defvar neomacs-perf-audit--profile-gate-response "")

(defun neomacs-perf-audit--profile-gate-filter (_process output)
  (setq neomacs-perf-audit--profile-gate-response
        (concat neomacs-perf-audit--profile-gate-response output)))

(defun neomacs-perf-audit--profile-gate-connect ()
  (let* ((port-text (getenv "NEOMACS_PERF_GATE_PORT"))
         (port (and port-text (string-to-number port-text))))
    (when (and port-text (not (> port 0)))
      (error "invalid audit-hot-path profile gate port %S" port-text))
    (when (and port-text
               (not (process-live-p neomacs-perf-audit--profile-gate-process)))
      (setq neomacs-perf-audit--profile-gate-process
            (make-network-process
             :name "neomacs-perf-audit-hot-path-gate"
             :family 'ipv4
             :host "127.0.0.1"
             :service port
             :coding 'binary
             :noquery t
             :filter #'neomacs-perf-audit--profile-gate-filter)))
    neomacs-perf-audit--profile-gate-process))

(defun neomacs-perf-audit--sampling-command (command)
  (let ((process (neomacs-perf-audit--profile-gate-connect)))
    (when process
      (setq neomacs-perf-audit--profile-gate-response "")
      (process-send-string process (concat command "\n"))
      (let ((deadline (+ (float-time) 30.0)))
        (while (and
                (not (and
                      (> (length neomacs-perf-audit--profile-gate-response) 0)
                      (= (aref neomacs-perf-audit--profile-gate-response
                               (1- (length neomacs-perf-audit--profile-gate-response)))
                         ?\n)))
                (< (float-time) deadline))
          (unless (process-live-p process)
            (error "audit-hot-path profile gate disconnected during %s" command))
          (accept-process-output process 0.05))
        (unless (equal neomacs-perf-audit--profile-gate-response "ack\n")
          (error "audit-hot-path profile gate rejected %s: %S"
                 command
                 neomacs-perf-audit--profile-gate-response))))))

(defun neomacs-perf-audit--close-profile-gate ()
  (when (processp neomacs-perf-audit--profile-gate-process)
    (delete-process neomacs-perf-audit--profile-gate-process)
    (setq neomacs-perf-audit--profile-gate-process nil)))

(defun neomacs-perf-audit--get-file-buffer-loop (iterations path expected)
  (let ((hits 0) (i 0))
    (while (< i iterations)
      (unless (eq (get-file-buffer path) expected)
        (error "get-file-buffer missed visiting buffer for %s" path))
      (setq hits (1+ hits) i (1+ i)))
    hits))

(defun neomacs-perf-audit--ascii-loop (iterations)
  (let ((nils 0) (i 0))
    (while (< i iterations)
      (unless (null (find-composition 1))
        (error "ASCII find-composition unexpectedly returned a composition"))
      (setq nils (1+ nils) i (1+ i)))
    nils))

(defun neomacs-perf-audit--combining-loop (iterations text)
  (let ((hits 0) (reuse 0) (prev nil) (i 0))
    (while (< i iterations)
      (let ((found (find-composition 0 nil text)))
        (unless (and (consp found) (= (nth 0 found) 0) (= (nth 1 found) 2))
          (error "combining find-composition missed: %S" found))
        (when (and prev (eq (nth 2 found) prev))
          (setq reuse (1+ reuse)))
        (setq prev (nth 2 found) hits (1+ hits) i (1+ i))))
    (list hits reuse)))

(byte-compile 'neomacs-perf-audit--get-file-buffer-loop)
(byte-compile 'neomacs-perf-audit--ascii-loop)
(byte-compile 'neomacs-perf-audit--combining-loop)

(defun neomacs-perf-audit--gc-us ()
  (round (* 1000000 gc-elapsed)))

(defun neomacs-perf-audit--run-file-buffers (iterations)
  (let ((dir (make-temp-file "neomacs-perf-gfb-" t))
        (bufs nil)
        (last nil)
        (expected nil)
        (hits 0))
    (unwind-protect
        (progn
          (dotimes (i neomacs-perf-audit--file-buffer-count)
            (let ((file (expand-file-name (format "f%04d.txt" i) dir)))
              (write-region "x" nil file nil 'silent)
              (let ((buffer (generate-new-buffer (format " *perf-gfb-%d*" i))))
                (with-current-buffer buffer
                  (setq buffer-file-name file)
                  (setq buffer-file-truename file))
                (push buffer bufs)
                (setq last file expected buffer))))
          (neomacs-perf-audit--get-file-buffer-loop 20 last expected)
          (garbage-collect)
          (neomacs-perf-audit--sampling-command "enable")
          (let ((gc0 gcs-done)
                (gct0 (neomacs-perf-audit--gc-us))
                (cpu-start (car (current-cpu-time)))
                (wall-start (float-time))
                cpu-end wall-end gc1 gct1)
            (unwind-protect
                (progn
                  (setq hits (neomacs-perf-audit--get-file-buffer-loop
                              iterations last expected))
                  (setq cpu-end (car (current-cpu-time))
                        wall-end (float-time)
                        gc1 gcs-done
                        gct1 (neomacs-perf-audit--gc-us)))
              (neomacs-perf-audit--sampling-command "disable"))
            (list hits
                  (- cpu-end cpu-start)
                  (round (* 1000000 (- wall-end wall-start)))
                  gc0 gc1 gct0 gct1
                  0)))
      (dolist (buffer bufs)
        (when (buffer-live-p buffer) (kill-buffer buffer)))
      (ignore-errors (delete-directory dir t)))))

(defun neomacs-perf-audit--run-ascii-line (iterations)
  (with-temp-buffer
    (insert (make-string neomacs-perf-audit--ascii-line-bytes ?a))
    (set-window-buffer (selected-window) (current-buffer))
    (unless (and auto-composition-mode
                 (get-buffer-window (current-buffer) t)
                 (= (buffer-size) neomacs-perf-audit--ascii-line-bytes))
      (error "ASCII composition row needs a displayed %d-byte line"
             neomacs-perf-audit--ascii-line-bytes))
    (neomacs-perf-audit--ascii-loop 20)
    (garbage-collect)
    (neomacs-perf-audit--sampling-command "enable")
    (let ((gc0 gcs-done)
          (gct0 (neomacs-perf-audit--gc-us))
          (cpu-start (car (current-cpu-time)))
          (wall-start (float-time))
          (nils 0)
          cpu-end wall-end gc1 gct1)
      (unwind-protect
          (progn
            (setq nils (neomacs-perf-audit--ascii-loop iterations))
            (setq cpu-end (car (current-cpu-time))
                  wall-end (float-time)
                  gc1 gcs-done
                  gct1 (neomacs-perf-audit--gc-us)))
        (neomacs-perf-audit--sampling-command "disable"))
      (list nils
            (- cpu-end cpu-start)
            (round (* 1000000 (- wall-end wall-start)))
            gc0 gc1 gct0 gct1
            0))))

(defun neomacs-perf-audit--run-combining (iterations)
  (let ((text (concat "e" (string #x0301))))
    (set-window-buffer (selected-window) (current-buffer))
    (unless (and auto-composition-mode (get-buffer-window (current-buffer) t))
      (error "combining composition row needs a displayed buffer"))
    (neomacs-perf-audit--combining-loop 20 text)
    (garbage-collect)
    (neomacs-perf-audit--sampling-command "enable")
    (let ((gc0 gcs-done)
          (gct0 (neomacs-perf-audit--gc-us))
          (cpu-start (car (current-cpu-time)))
          (wall-start (float-time))
          (result nil)
          cpu-end wall-end gc1 gct1)
      (unwind-protect
          (progn
            (setq result (neomacs-perf-audit--combining-loop iterations text))
            (setq cpu-end (car (current-cpu-time))
                  wall-end (float-time)
                  gc1 gcs-done
                  gct1 (neomacs-perf-audit--gc-us)))
        (neomacs-perf-audit--sampling-command "disable"))
      (list (car result)
            (- cpu-end cpu-start)
            (round (* 1000000 (- wall-end wall-start)))
            gc0 gc1 gct0 gct1
            (cadr result)))))

(defun neomacs-perf-audit--run ()
  (let* ((scenario (or (getenv "NEOMACS_PERF_SCENARIO_ID")
                       (getenv "NEOMACS_PERF_WORKLOAD")))
         (iterations (string-to-number (or (getenv "NEOMACS_PERF_ITERATIONS") "0")))
         (compiled (and (byte-code-function-p
                         (symbol-function 'neomacs-perf-audit--get-file-buffer-loop))
                        (byte-code-function-p
                         (symbol-function 'neomacs-perf-audit--ascii-loop))
                        (byte-code-function-p
                         (symbol-function 'neomacs-perf-audit--combining-loop))))
         (elapsed-us 0) (wall-us 0) (completed 0)
         (gc0 0) (gc1 0) (gct0 0) (gct1 0) (reuse 0)
         (status "error") (error-message nil))
    (condition-case err
        (progn
          (unless (and (> iterations 0) compiled)
            (error "Invalid audit-hot-path input or uncompiled loop"))
          (let ((result
                 (pcase scenario
                   ("get-file-buffer-many-buffers"
                    (neomacs-perf-audit--run-file-buffers iterations))
                   ("find-composition-long-ascii-line"
                    (neomacs-perf-audit--run-ascii-line iterations))
                   ("find-composition-combining-repeat"
                    (neomacs-perf-audit--run-combining iterations))
                   (_ (error "unknown audit-hot-path scenario %S" scenario)))))
            (setq completed (nth 0 result)
                  elapsed-us (nth 1 result)
                  wall-us (nth 2 result)
                  gc0 (nth 3 result)
                  gc1 (nth 4 result)
                  gct0 (nth 5 result)
                  gct1 (nth 6 result)
                  reuse (nth 7 result)
                  status "ok")))
      (error (setq error-message (error-message-string err))))
    (neomacs-perf-audit--close-profile-gate)
    (with-temp-file (getenv "NEOMACS_PERF_RESULT")
      (insert
       (json-serialize
        `((schema_version . 1) (scenario . ,scenario) (status . ,status)
          (iterations . ,iterations) (elapsed_us . ,elapsed-us)
          (elapsed_wall_us . ,wall-us) (completed_operations . ,completed)
          (file_buffer_count . ,neomacs-perf-audit--file-buffer-count)
          (ascii_line_bytes . ,neomacs-perf-audit--ascii-line-bytes)
          (eq_reuse_count . ,reuse)
          (gcs_done_start . ,gc0) (gcs_done_end . ,gc1)
          (gcs_done_delta . ,(- gc1 gc0))
          (gc_elapsed_us_start . ,gct0) (gc_elapsed_us_end . ,gct1)
          (gc_elapsed_us_delta . ,(- gct1 gct0))
          (bytecode_compiled . ,(if compiled t :json-false))
          (error . ,error-message))
        :false-object :json-false :null-object nil)))
    (write-region "done\n" nil (getenv "SENTINEL") nil 'silent)
    ;; Structured workload errors are reported via scenario-result.json and
    ;; validated by the Rust harness; exit 0 once both files are written so
    ;; the harness does not discard the structured error as an infra failure.
    (kill-emacs 0)))

(if noninteractive
    (neomacs-perf-audit--run)
  (run-at-time 0 nil #'neomacs-perf-audit--run))

;;; audit-hot-path.el ends here
