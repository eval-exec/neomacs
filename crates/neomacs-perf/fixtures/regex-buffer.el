;;; regex-buffer.el --- regexp work over a whole buffer -*- lexical-binding: t; -*-
;; One operation walks a generated Emacs Lisp buffer with every regexp of the
;; scenario.  The gap sits in the middle of the text, as after an edit there.
;; Compilation, warmup, collection and result validation are outside sampling.
(require 'bytecomp)
(require 'json)

(defvar neomacs-perf-regex-buffer--gate-process nil)
(defvar neomacs-perf-regex-buffer--gate-response "")

(defun neomacs-perf-regex-buffer--gate-filter (_process output)
  (setq neomacs-perf-regex-buffer--gate-response
        (concat neomacs-perf-regex-buffer--gate-response output)))

(defun neomacs-perf-regex-buffer--sampling-command (command)
  (let ((port-text (getenv "NEOMACS_PERF_GATE_PORT")))
    (when port-text
      (unless (process-live-p neomacs-perf-regex-buffer--gate-process)
        (setq neomacs-perf-regex-buffer--gate-process
              (make-network-process
               :name "neomacs-perf-regex-buffer-gate"
               :family 'ipv4 :host "127.0.0.1"
               :service (string-to-number port-text)
               :coding 'binary :noquery t
               :filter #'neomacs-perf-regex-buffer--gate-filter)))
      (setq neomacs-perf-regex-buffer--gate-response "")
      (process-send-string neomacs-perf-regex-buffer--gate-process
                           (concat command "\n"))
      (let ((deadline (+ (float-time) 30.0)))
        (while (and (not (string-suffix-p
                          "\n" neomacs-perf-regex-buffer--gate-response))
                    (< (float-time) deadline))
          (unless (process-live-p neomacs-perf-regex-buffer--gate-process)
            (error "regex-buffer gate disconnected during %s" command))
          (accept-process-output
           neomacs-perf-regex-buffer--gate-process 0.05 nil 1)))
      (unless (equal neomacs-perf-regex-buffer--gate-response "ack\n")
        (error "regex-buffer gate rejected %s: %S"
               command neomacs-perf-regex-buffer--gate-response)))))

(defconst neomacs-perf-regex-buffer--block
  "(defun sample-visit-%d (buffer &optional limit)
  \"Visit BUFFER, stopping at LIMIT.
The the default is \\\"none\\\"; see `sample-limit' for version 31.%d.\"
  (let* ((count %d) (scale 0.75))
    ;; Skip the header first, then walk the body — naïvely.
    (when (looking-at \"[ \\t]*\\\\(?:;+\\\\|$\\\\)\")
      (forward-line 1))
\t
    (save-excursion
      (unless (eobp)
        (sample-record-entry buffer (* count scale) \"caf\u00e9 \\\\ done\")))))

(defvar sample-limit-%d nil
  \"Upper bound used by `sample-visit'.\")

"
  "One generated definition group; every regexp below matches in it.")

(defconst neomacs-perf-regex-buffer--patterns
  '("save-excursion"
    "zzqqxx"
    "(\\(defun\\|defvar\\|defmacro\\|defcustom\\|defconst\\|cl-defun\\)[ \t]"
    "^(def\\(?:un\\|var\\|custom\\)\\s-+\\(\\(?:\\sw\\|\\s_\\)+\\)"
    "[0-9]+\\.[0-9]+"
    "\"\\(?:[^\"\\]\\|\\\\.\\)*\""
    ";;+ \\(.*\\)$"
    "^[ \t]*$"
    "\\(\\sw+\\)-\\(\\sw+\\)"
    "\\_<\\(?:let\\*?\\|when\\|unless\\)\\_>"
    "\\([a-z]+\\) \\1"))

;; Few bytes can start these, and most text has none of them.
(defconst neomacs-perf-regex-buffer--number-patterns
  '("[0-9]+\\.[0-9]+"
    "\\_<[0-9]+\\_>"
    "[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+"
    "[0-9]\\{4\\}-[0-9]\\{2\\}-[0-9]\\{2\\}"))

;; Mostly first-character misses, as in indentation and font-lock code.
(defconst neomacs-perf-regex-buffer--line-patterns
  '("zzqqxx"
    "(def\\(?:un\\|var\\)"
    "[ \t]*;+"
    "\\s-*\\(?:when\\|unless\\)\\_>"
    "[ \t]*$"))

(defsubst neomacs-perf-regex-buffer--mix (sum start end)
  (logand (+ (* sum 31) (* start 7) end 1) #xfffffff))

(defun neomacs-perf-regex-buffer--forward (patterns)
  (let ((matches 0) (sum 0))
    (dolist (pattern patterns)
      (goto-char (point-min))
      (while (and pattern (re-search-forward pattern nil t))
        (setq matches (1+ matches)
              sum (neomacs-perf-regex-buffer--mix
                   sum (match-beginning 0) (match-end 0)))
        (when (= (match-beginning 0) (match-end 0))
          (if (eobp) (setq pattern nil) (forward-char 1)))))
    (cons matches sum)))

(defun neomacs-perf-regex-buffer--backward (patterns)
  (let ((matches 0) (sum 0))
    (dolist (pattern patterns)
      (goto-char (point-max))
      (while (and pattern (re-search-backward pattern nil t))
        (setq matches (1+ matches)
              sum (neomacs-perf-regex-buffer--mix
                   sum (match-beginning 0) (match-end 0)))
        (when (= (match-beginning 0) (match-end 0))
          (if (bobp) (setq pattern nil) (forward-char -1)))))
    (cons matches sum)))

(defun neomacs-perf-regex-buffer--looking-at (patterns)
  (let ((matches 0) (sum 0))
    (goto-char (point-min))
    (while (not (eobp))
      (dolist (pattern patterns)
        (when (looking-at pattern)
          (setq matches (1+ matches)
                sum (neomacs-perf-regex-buffer--mix
                     sum (match-beginning 0) (match-end 0)))))
      (forward-line 1))
    (cons matches sum)))

(defun neomacs-perf-regex-buffer--loop (iterations pass patterns)
  (let (answer)
    (dotimes (_ iterations)
      (setq answer (funcall pass patterns)))
    answer))

(defconst neomacs-perf-regex-buffer--functions
  '(neomacs-perf-regex-buffer--forward
    neomacs-perf-regex-buffer--backward
    neomacs-perf-regex-buffer--looking-at
    neomacs-perf-regex-buffer--loop))

;; NAME PASS PATTERNS CASE-FOLD SPARSE-DIGITS
(defconst neomacs-perf-regex-buffer--cases
  `(("regex-buffer-forward" neomacs-perf-regex-buffer--forward
     ,neomacs-perf-regex-buffer--patterns nil)
    ("regex-buffer-forward-casefold" neomacs-perf-regex-buffer--forward
     ,neomacs-perf-regex-buffer--patterns t)
    ("regex-buffer-numbers" neomacs-perf-regex-buffer--forward
     ,neomacs-perf-regex-buffer--number-patterns t t)
    ("regex-buffer-backward" neomacs-perf-regex-buffer--backward
     ,neomacs-perf-regex-buffer--patterns nil)
    ("regex-buffer-looking-at" neomacs-perf-regex-buffer--looking-at
     ,neomacs-perf-regex-buffer--line-patterns nil)))

;; With SPARSE-DIGITS four blocks in five have none, which leaves about as
;; many numbers per kilobyte as lisp/simple.el has.
(defun neomacs-perf-regex-buffer--insert-text (sparse-digits)
  (dotimes (index 200)
    (let ((block (format neomacs-perf-regex-buffer--block
                         index (% index 7) (* index 3) index)))
      (insert (if (and sparse-digits (/= (% index 5) 0))
                  (replace-regexp-in-string "[0-9]" "n" block)
                block))))
  ;; Leave the gap in the middle.
  (goto-char (/ (point-max) 2))
  (insert "x")
  (delete-char -1))

(defun neomacs-perf-regex-buffer--run ()
  (let* ((scenario (getenv "NEOMACS_PERF_WORKLOAD"))
         (iterations (string-to-number
                      (or (getenv "NEOMACS_PERF_ITERATIONS") "0")))
         (case (assoc scenario neomacs-perf-regex-buffer--cases))
         (compiled nil) (elapsed-us 0) (wall-us 0) (completed 0)
         (answer '(0 . 0)) (buffer-size 0) (buffer-bytes 0)
         (status "error") (error-message nil) (exit-code 2))
    (condition-case err
        (with-temp-buffer
          (unless (and case (> iterations 0))
            (error "Invalid regex-buffer scenario or iteration count"))
          (mapc #'byte-compile neomacs-perf-regex-buffer--functions)
          (setq compiled t)
          (dolist (function neomacs-perf-regex-buffer--functions)
            (unless (byte-code-function-p (symbol-function function))
              (setq compiled nil)
              (error "Expected bytecode for %s" function)))
          (set-buffer-multibyte t)
          (set-syntax-table emacs-lisp-mode-syntax-table)
          (neomacs-perf-regex-buffer--insert-text (nth 4 case))
          (setq buffer-size (buffer-size)
                buffer-bytes (1- (position-bytes (point-max))))
          (let* ((pass (nth 1 case)) (patterns (nth 2 case))
                 (case-fold-search (nth 3 case))
                 (warmup (neomacs-perf-regex-buffer--loop 3 pass patterns)))
            (garbage-collect)
            (neomacs-perf-regex-buffer--sampling-command "enable")
            (unwind-protect
                (let ((cpu-start (car (current-cpu-time)))
                      (wall-start (float-time)))
                  (setq answer (neomacs-perf-regex-buffer--loop
                                iterations pass patterns)
                        wall-us (round (* 1000000 (- (float-time) wall-start)))
                        elapsed-us (- (car (current-cpu-time)) cpu-start)))
              (neomacs-perf-regex-buffer--sampling-command "disable"))
            (unless (equal answer warmup)
              (error "Unstable matches: %S then %S" warmup answer))
            (setq completed iterations status "ok" exit-code 0)))
      (error (setq error-message (error-message-string err))))
    (when (processp neomacs-perf-regex-buffer--gate-process)
      (delete-process neomacs-perf-regex-buffer--gate-process))
    (let ((coding-system-for-write 'utf-8-unix))
      (with-temp-file (getenv "NEOMACS_PERF_RESULT")
        (insert
         (json-serialize
          `((schema_version . 1) (scenario . ,scenario) (status . ,status)
            (iterations . ,iterations) (completed_operations . ,completed)
            (elapsed_us . ,elapsed-us) (elapsed_wall_us . ,wall-us)
            (matches . ,(car answer)) (match_checksum . ,(cdr answer))
            (buffer_size . ,buffer-size) (buffer_bytes . ,buffer-bytes)
            (bytecode_compiled . ,(if compiled t :json-false))
            (error . ,error-message))
          :false-object :json-false :null-object nil))))
    (write-region "done\n" nil (getenv "SENTINEL") nil 'silent)
    (kill-emacs exit-code)))

(if noninteractive
    (neomacs-perf-regex-buffer--run)
  (run-at-time 0 nil #'neomacs-perf-regex-buffer--run))
;;; regex-buffer.el ends here
