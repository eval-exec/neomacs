;;; editor-workloads.el --- correctness-gated editor workflows -*- lexical-binding: t; -*-

(require 'cl-lib)
(require 'json)

(defvar neomacs-perf-workload--gate-process nil)
(defvar neomacs-perf-workload--gate-response "")

(defun neomacs-perf-workload--required-environment (name)
  (or (getenv name)
      (error "required performance environment variable %s is absent" name)))

(defun neomacs-perf-workload--gate-filter (_process output)
  (setq neomacs-perf-workload--gate-response
        (concat neomacs-perf-workload--gate-response output)))

(defun neomacs-perf-workload--sampling-command (command)
  (let ((port-text (getenv "NEOMACS_PERF_GATE_PORT")))
    (when port-text
      (unless (process-live-p neomacs-perf-workload--gate-process)
        (setq neomacs-perf-workload--gate-process
              (make-network-process
               :name "neomacs-perf-workload-gate"
               :family 'ipv4 :host "127.0.0.1"
               :service (string-to-number port-text)
               :coding 'binary :noquery t
               :filter #'neomacs-perf-workload--gate-filter)))
      (setq neomacs-perf-workload--gate-response "")
      (process-send-string neomacs-perf-workload--gate-process
                           (concat command "\n"))
      (let ((deadline (+ (float-time) 30.0)))
        (while (and (not (string-suffix-p "\n" neomacs-perf-workload--gate-response))
                    (< (float-time) deadline))
          (unless (process-live-p neomacs-perf-workload--gate-process)
            (error "performance gate disconnected during %s" command))
          ;; Wait only for the controller; due timers must not add unrelated
          ;; callback work after perf has enabled its counters.
          (accept-process-output neomacs-perf-workload--gate-process 0.05 nil 1)))
      (unless (equal neomacs-perf-workload--gate-response "ack\n")
        (error "performance gate rejected %s: %S"
               command neomacs-perf-workload--gate-response)))))

(defun neomacs-perf-workload--sampling-command-ack (command)
  "Return t only after the existing gate acknowledges COMMAND.

Diagnostic metadata belongs to this invocation.  This adds no shared Lisp
cache or mutator state and reads the existing observable `gcs-done' counter."
  (unless (getenv "NEOMACS_PERF_GATE_PORT")
    (error "GC window diagnostics require an acknowledged sampling gate"))
  (neomacs-perf-workload--sampling-command command)
  (unless (equal neomacs-perf-workload--gate-response "ack\n")
    (error "GC window diagnostics lack a %s acknowledgement" command))
  t)

(defun neomacs-perf-workload--cpu-us ()
  (car (current-cpu-time)))

(defun neomacs-perf-workload--checksum ()
  (secure-hash 'sha256 (current-buffer)))

(defun neomacs-perf-workload--time (function)
  (let ((started (neomacs-perf-workload--cpu-us)))
    (funcall function)
    (max 1 (- (neomacs-perf-workload--cpu-us) started))))

(defvar neomacs-perf-workload--lsp-payload nil
  "The `textDocument/publishDiagnostics' plist the lsp-json-rpc row round-trips.")

(defvar neomacs-perf-workload--latency-trace nil
  "Reverse-ordered per-keystroke records, when latency tracing is on.")

(defun neomacs-perf-workload--latency-time (function)
  "Wall-clock microseconds spent in FUNCTION: one input-to-redisplay sample.

When NEOMACS_PERF_LATENCY_TRACE_FILE names a path, also record what that
wall time was made of.  A keystroke whose wall time is CPU time is doing
work a profiler can attribute; one whose wall time is not is waiting on
something outside this process -- the compositor, the GPU queue, the page
cache, the scheduler -- and no amount of profiling the editor will find
it.  Percentiles alone cannot tell those two tails apart, and they call
for opposite work.  Collection is broken out because it is the usual
first suspect and deserves to be confirmed or cleared by number."
  (let ((started-wall (float-time))
        (started-cpu (neomacs-perf-workload--cpu-us))
        (started-gcs gcs-done)
        (started-gc-us (round (* 1000000 gc-elapsed))))
    (funcall function)
    (let ((wall-us (max 1 (round (* 1000000 (- (float-time) started-wall))))))
      (when (getenv "NEOMACS_PERF_LATENCY_TRACE_FILE")
        (push (list wall-us
                    (- (neomacs-perf-workload--cpu-us) started-cpu)
                    (- gcs-done started-gcs)
                    (- (round (* 1000000 gc-elapsed)) started-gc-us)
                    (round (* 1000000 started-wall)))
              neomacs-perf-workload--latency-trace))
      wall-us)))

(defun neomacs-perf-workload--restore (text point)
  (unless (equal text (buffer-substring-no-properties (point-min) (point-max)))
    (let ((inhibit-read-only t))
      (erase-buffer)
      (insert text)))
  (goto-char (min point (point-max))))

(defun neomacs-perf-workload--single-edit-cycle ()
  (goto-char (point-max))
  (let ((last-command-event ?x))
    (call-interactively #'self-insert-command))
  (font-lock-ensure (line-beginning-position) (line-end-position))
  (redisplay t)
  (delete-char -1)
  (redisplay t))

;; Review-only workload variants. Resolve the selector and replace the cycle
;; before the sampling gate; the ordinary edit loop has no diagnostic branch.
(defvar neomacs-perf-workload--sustained-edit-case
  (and (equal (getenv "NEOMACS_PERF_WORKLOAD") "sustained-editing")
       (let ((value (getenv "NEOMACS_PERF_SUSTAINED_EDIT_CASE")))
         (and (member value '("join" "text-scale-join" "text-scale-typing"))
              value))))

(when (member neomacs-perf-workload--sustained-edit-case
              '("join" "text-scale-join"))
  (defun neomacs-perf-workload--single-edit-cycle ()
    ;; A newline deletion near the lower visible rows, followed by its exact
    ;; inverse, with an accepted display after each edit.
    (end-of-line)
    (unless (eq (char-after) ?\n)
      (error "join review fixture lacks a line boundary"))
    (delete-char 1)
    (redisplay t)
    (insert "\n")
    (redisplay t)))

(defun neomacs-perf-workload--warm-sustained-visible ()
  "Settle the selected review workload before instruction sampling."
  (when (member neomacs-perf-workload--sustained-edit-case
                '("text-scale-join" "text-scale-typing"))
    (require 'face-remap)
    (text-scale-set 1))
  (if (member neomacs-perf-workload--sustained-edit-case
              '("join" "text-scale-join"))
      (progn
        ;; Keep this damage a pure deletion: fontification's widened property
        ;; spans are a separate conservative horizon-retry case.
        (font-lock-mode -1)
        (goto-char (point-min))
        (forward-line 24)
        (end-of-line)
        (set-window-start (selected-window) (point-min)))
    (goto-char (point-max)))
  (redisplay t))

(defun neomacs-perf-workload--type-phase ()
  (goto-char (point-max))
  (dolist (line '("(defun sim--generated (x y)"
                  "  \"Docstring for the generated function.\""
                  "  (let ((acc nil))"
                  "    (dotimes (i (+ x y))"
                  "      (push (* i i) acc))"
                  "    (nreverse acc)))"))
    (dolist (character (string-to-list line))
      (insert character)
      (font-lock-ensure (line-beginning-position) (line-end-position)))
    (insert "\n")))

(defun neomacs-perf-workload--comment-phase ()
  (goto-char (point-min))
  (forward-line 300)
  (let ((start (line-beginning-position)))
    (forward-line 100)
    (comment-region start (point))
    (uncomment-region start (point))))

(defun neomacs-perf-workload--kill-yank-phase ()
  (goto-char (point-min))
  (dotimes (_ 20)
    (goto-char (point-min))
    (forward-line 100)
    (let ((start (point)))
      (forward-line 50)
      (kill-region start (point))
      (goto-char (point-max))
      (yank))))

(defun neomacs-perf-workload--indent-phase ()
  (goto-char (point-min))
  (forward-line 200)
  (let ((start (point)))
    (forward-line 400)
    (indent-region start (point))))

(defun neomacs-perf-workload--regex-phase ()
  (goto-char (point-min))
  (let ((matches 0))
    (while (re-search-forward "(defun \\([-a-z0-9]+\\)" nil t)
      (setq matches (1+ matches)))
    matches))

(defun neomacs-perf-workload--search-phase ()
  (dotimes (_ 50)
    (neomacs-perf-workload--regex-phase)))

(defun neomacs-perf-workload--replace-phase ()
  (goto-char (point-min))
  (while (re-search-forward "\\_<byte-compile\\_>" nil t)
    (replace-match "byte-compile" t t))
  (font-lock-ensure (point-min) (point-max)))

(defun neomacs-perf-workload--undo-redo-phase ()
  (buffer-enable-undo)
  (dotimes (_ 10)
    (goto-char (point-max))
    (let ((start (point)))
      (dolist (line '("(defun sim--undo-probe (n)" "  (* n n))"))
        (insert line "\n"))
      (undo-boundary)
      (delete-region start (point-max))
      (undo-boundary))
    (primitive-undo 2 buffer-undo-list)))

(defun neomacs-perf-workload--isearch-phase ()
  (let ((needles '("d" "de" "def" "defu" "defun" "defun ")))
    (dotimes (_ 5)
      (dolist (needle needles)
        (goto-char (point-min))
        (while (search-forward needle nil t))))))

(defun neomacs-perf-workload--buffer-switch-phase ()
  (let ((buffers
         (cl-loop for index below 8
                  collect
                  (let ((buffer (generate-new-buffer
                                 (format " sim-buf-%d" index))))
                    (with-current-buffer buffer
                      (insert (format ";; buffer %d\n(defvar sim-var-%d %d)\n"
                                      index index index))
                      (emacs-lisp-mode))
                    buffer))))
    (unwind-protect
        (dotimes (_ 200)
          (dolist (buffer buffers)
            (with-current-buffer buffer
              (goto-char (point-min))
              (forward-line 1)
              (end-of-line))))
      (mapc #'kill-buffer buffers))))

(defun neomacs-perf-workload--how-many-phase ()
  (goto-char (point-min))
  (while (re-search-forward "\\_<let\\*?\\_>" nil t)))

(defun neomacs-perf-workload--motion-phase ()
  (goto-char (point-min))
  (while (not (eobp))
    (forward-line 1)
    (end-of-line)
    (beginning-of-line)))

(defconst neomacs-perf-workload--org-subjects
  ["release prep" "design review" "reading log" "bug hunt" "pairing session"
   "refactor pass" "research spike" "profiling notes" "triage" "retro"]
  "Heading subjects, cycled so the document is deterministic.")

(defun neomacs-perf-workload--insert-org-document (sections)
  "Insert SECTIONS of Org markup of the kind a real Org file carries.

The `org-editing' row builds headings, property drawers and tables and
nothing else, so its per-iteration `font-lock-ensure\' over the whole
buffer never reaches Org\'s expensive matchers: `org-activate-links\',
`org-do-emphasis-faces\' and `org-fontify-meta-lines-and-blocks\' have
nothing to match.  Measured against the Org manual (doc/misc/org.org,
23,370 lines), that fixture has 0 links, 0 emphasis markers, 0 `#+\'
lines, 0 list items and 0 timestamps per 100 lines where the manual has
2.3, 19.3, 15.5, 6.1 and 0.2 -- while carrying 15x the manual\'s table
rows and 6.6x its property drawers.

This emits the same 150 TODO headings and keeps a table in every section,
so the timed operation is unchanged and the two rows stay comparable.
What differs is everything around them: tags, a scheduled timestamp, a
paragraph carrying two links and three emphasis forms, a checkbox list
item, and a source block.  Cycled from constants and indexed by section,
so every machine builds a byte-identical document.

Every section carries every construct, which makes this an UPPER bound
rather than an average file.  Measured per 100 lines against the manual,
`#+\' lines (14.3 vs 15.5) and list items (7.1 vs 6.1) land where the
manual has them, while links (21.4 vs 2.3), emphasis (35.7 vs 19.3) and
timestamps (7.1 vs 0.2) run above it.  The plain row is the lower bound --
zero of all of them -- so a real file sits between the two rows, which is
the point of keeping both."
  (dotimes (section sections)
    (insert
     (format "* TODO %s %d  :work:proj%d:\n"
             (aref neomacs-perf-workload--org-subjects
                   (mod section (length neomacs-perf-workload--org-subjects)))
             section (mod section 7))
     (format "SCHEDULED: <2026-09-%02d Sat>\n" (1+ (mod section 28)))
     (format ":PROPERTIES:\n:ID: item-%d\n:END:\n" section)
     (format (concat "See [[file:notes.org::*Section %d][the note]] and"
                     " [[https://example.invalid/%d][upstream]] for *context*;"
                     " the /interesting/ part is ~code~ plus =verbatim=.\n")
             section section)
     (format "- [ ] follow up on *item %d* with the [[https://example.invalid/a][owner]]\n"
             section)
     (format "#+BEGIN_SRC emacs-lisp\n(defun sim--section-%d (x) (* x x))\n#+END_SRC\n"
             section)
     "| Name | Value |\n|------+-------|\n| alpha | 1 |\n\n")))

(defconst neomacs-perf-workload--cjk-chars
  "検索表示確認日本語漢字平仮名片中韓越文列幅計測フォールバック顔変更脈動再描画行末面外折返段落選択候補強調注釈境界線圏層厚"
  "Sixty distinct CJK characters the pulse row displays.")

(defconst neomacs-perf-workload--pulse-colors
  '("#5b0000" "#6b1100" "#7b2200" "#8b3300" "#9b4400"
    "#ab5500" "#bb6600" "#cb7700" "#db8800" "#eb9900")
  "One background per `pulse-iterations' step.
`pulse-tick' writes a new color each iteration. This row does those
writes without the timer delay.")

(defun neomacs-perf-workload--insert-cjk-buffer ()
  "Insert twenty lines of the fixed CJK sample."
  (dotimes (_ 20)
    (insert neomacs-perf-workload--cjk-chars "\n")))

(defun neomacs-perf-workload--cjk-distinct-count ()
  "Count characters at or above U+3000 in the current buffer."
  (let ((seen (make-hash-table :test 'eq)))
    (save-excursion
      (goto-char (point-min))
      (while (not (eobp))
        (let ((ch (char-after)))
          (when (and ch (>= ch #x3000))
            (puthash ch t seen)))
        (forward-char 1)))
    (hash-table-count seen)))

(defvar neomacs-perf-workload--redisplay-count 0
  "Redisplays the CJK pulse performed. Other workloads leave this 0.")

(defvar neomacs-perf-workload--cjk-displayed nil
  "Non-nil when every CJK pulse redisplay showed a CJK character.")

(defconst neomacs-perf-workload--carryover-chunk-count 64
  "Atomic pipe chunks (`<= PIPE_BUF` = 4096 bytes) per `process-output-carryover' iteration.")

(defconst neomacs-perf-workload--carryover-stall-timeout-secs 20.0
  "Wall-clock seconds of no forward progress before `process-output-carryover' fails fast.")

(defconst neomacs-perf-workload--carryover-max-accepts-sanity 10000
  "Sanity upper bound on `accept-process-output' iterations per chunk/EOF against zero-time tight loops.")

(defvar neomacs-perf-workload--carryover-chunks nil
  "Pre-sliced unibyte chunks for `process-output-carryover'.")

(defvar neomacs-perf-workload--carryover-expected-lens nil
  "Vector of exact expected decoded character counts per carryover chunk.")

(defvar neomacs-perf-workload--carryover-ref-md5 nil
  "Expected MD5 of the decoded `process-output-carryover' stream.")

(defvar neomacs-perf-workload--carryover-ref-chars 0
  "Expected character count of the decoded `process-output-carryover' stream.")

(defun neomacs-perf-workload--prepare-carryover-stream ()
  "Build 64 `<= 4096'-byte chunks that split UTF-8 and CRLF across every boundary.

Chunk 0 ends mid-2-byte UTF-8 while its earlier CRLF lines resolve sticky
`utf-8' -> `utf-8-dos'; subsequent boundaries cycle 3-byte UTF-8, 4-byte
UTF-8, trailing CR (DOS EOL lookahead), and 2-byte UTF-8 across all 63
boundaries.  Every chunk is `<= 4096' bytes (POSIX `PIPE_BUF'), so a
lockstep write through `cat' delivers one atomic read per chunk."
  (let* ((unit (encode-coding-string
                "alpha=123 cafe\u00e9 \u3042\u65e5 \U0001f600 line\r\n"
                'utf-8-unix))
         (raw (apply #'concat (make-list 7300 unit)))
         (total (length raw))
         (target neomacs-perf-workload--carryover-chunk-count)
         (step (/ total target))
         (pos 0)
         (chunks nil)
         (expected nil)
         (carry ""))
    (dotimes (i target)
      (let* ((end (if (= i (1- target))
                      total
                    (let ((mode (% (1+ i) 4))
                          (p (min (+ pos step) (- total 4)))
                          (limit (min (+ pos 4090) (- total 4)))
                          (found nil))
                      (while (and (< p limit) (not found))
                        (let ((b0 (aref raw p))
                              (b1 (aref raw (1+ p))))
                          (cond
                           ((and (= mode 0) (= b0 ?\r) (= b1 ?\n))
                            (setq found (1+ p)))
                           ((and (= mode 1) (= b0 #xc3) (= b1 #xa9))
                            (setq found (1+ p)))
                           ((and (= mode 2) (= b0 #xe3) (= b1 #x81))
                            (setq found (+ p 2)))
                           ((and (= mode 3) (= b0 #xf0) (= b1 #x9f))
                            (setq found (+ p 3)))))
                        (setq p (1+ p)))
                      (or found (error "carryover boundary %d not found" i)))))
             (chunk (substring raw pos end)))
        (when (> (length chunk) 4096)
          (error "carryover chunk %d exceeds PIPE_BUF: %d" i (length chunk)))
        (push chunk chunks)
        (setq pos end)))
    (setq chunks (nreverse chunks))
    (let ((chunk-idx 0))
      (dolist (ch chunks)
        (let* ((comb (concat carry ch))
               (len (length comb))
               (cut len))
          (cond
           ((and (> len 0) (= (aref comb (1- len)) ?\r))
            (setq cut (1- len)))
           ((and (> len 0) (>= (aref comb (1- len)) #xc0))
            (setq cut (1- len)))
           ((and (> len 1) (>= (aref comb (- len 2)) #xe0))
            (setq cut (- len 2)))
           ((and (> len 2) (>= (aref comb (- len 3)) #xf0))
            (setq cut (- len 3))))
          (push (length (decode-coding-string (substring comb 0 cut) 'utf-8-dos))
                expected)
          (setq carry (substring comb cut))
          (when (and (< chunk-idx (1- target)) (= (length carry) 0))
            (error "carryover boundary %d carried 0 bytes" chunk-idx))
          (setq chunk-idx (1+ chunk-idx)))))
    (unless (equal carry "")
      (error "carryover stream left %d trailing bytes" (length carry)))
    (let ((ref (decode-coding-string raw 'utf-8-dos)))
      (setq neomacs-perf-workload--carryover-chunks (vconcat chunks)
            neomacs-perf-workload--carryover-expected-lens (vconcat (nreverse expected))
            neomacs-perf-workload--carryover-ref-md5 (md5 ref)
            neomacs-perf-workload--carryover-ref-chars (length ref)))))

(defun neomacs-perf-workload--run-process-output-carryover ()
  "Stream the prepared 64-chunk payload through an async pipe `cat' filter.
Returns (FILTER-CALLS CARRYOVER-BOUNDARIES VERIFIED-P)."
  (let* ((process-adaptive-read-buffering nil)
         (chunks neomacs-perf-workload--carryover-chunks)
         (expected neomacs-perf-workload--carryover-expected-lens)
         (count (length chunks))
         (filter-calls 0)
         (observed-boundaries 0)
         (chunk-got 0)
         (buf (generate-new-buffer " *neomacs-perf-carryover*")))
    (unwind-protect
        (let ((proc (make-process
                     :name "neomacs-perf-carryover"
                     :buffer nil
                     :command '("cat")
                     :coding '(utf-8 . no-conversion)
                     :connection-type 'pipe
                     :noquery t
                     :sentinel #'ignore
                     :filter (lambda (_p str)
                               (setq filter-calls (1+ filter-calls)
                                     chunk-got (+ chunk-got (length str)))
                               (with-current-buffer buf
                                 (goto-char (point-max))
                                 (insert str))))))
          (unwind-protect
              (progn
                (dotimes (i count)
                  (let ((want (aref expected i))
                        (attempts 0)
                        (prev-got 0)
                        (last-progress (float-time)))
                    (setq chunk-got 0)
                    (process-send-string proc (aref chunks i))
                    (while (and (< chunk-got want)
                                (< (- (float-time) last-progress)
                                   neomacs-perf-workload--carryover-stall-timeout-secs)
                                (< attempts neomacs-perf-workload--carryover-max-accepts-sanity))
                      (accept-process-output proc 0.1)
                      (setq attempts (1+ attempts))
                      (when (> chunk-got prev-got)
                        (setq prev-got chunk-got
                              last-progress (float-time))))
                    (unless (= chunk-got want)
                      (error "process-output-carryover chunk %d stalled after %.2fs (%d accepts): got %d want %d"
                             i (- (float-time) last-progress) attempts chunk-got want))
                    (when (< i (1- count))
                      (setq observed-boundaries (1+ observed-boundaries)))))
                (process-send-eof proc)
                (let ((eof-attempts 0)
                      (eof-start (float-time)))
                  (while (and (process-live-p proc)
                              (< (- (float-time) eof-start)
                                 neomacs-perf-workload--carryover-stall-timeout-secs)
                              (< eof-attempts neomacs-perf-workload--carryover-max-accepts-sanity))
                    (accept-process-output proc 0.05)
                    (setq eof-attempts (1+ eof-attempts)))
                  (when (process-live-p proc)
                    (error "process-output-carryover process still live after %.2fs (%d EOF accepts)"
                           (- (float-time) eof-start) eof-attempts))))
            (when (process-live-p proc)
              (delete-process proc)))
          (let* ((got (with-current-buffer buf (buffer-string)))
                 (verified (and (eq last-coding-system-used 'utf-8-dos)
                                (= (length got) neomacs-perf-workload--carryover-ref-chars)
                                (equal (md5 got) neomacs-perf-workload--carryover-ref-md5))))
            (list filter-calls observed-boundaries verified)))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(defun neomacs-perf-workload--pulse-face-steps ()
  "Apply one xref pulse and redisplay after every face write.

`lisp/pulse.el' does the writes from `pulse-tick' on a timer
(`pulse-delay'). The delay is a UI pause, so this row applies the same
face writes synchronously, calls `redisplay' after each one, and returns
how many landed. It refuses a `pulse-iterations' other than 10. A
redisplay that does not show the CJK line is an error."
  (require 'pulse)
  (unless (eq pulse-iterations 10)
    (error "cjk-font-lock-pulse expects pulse-iterations 10, got %s"
           pulse-iterations))
  (unless (= (length neomacs-perf-workload--pulse-colors) pulse-iterations)
    (error "pulse color list must have one entry per pulse-iterations"))
  (let ((steps 0))
    (dotimes (i pulse-iterations)
      (set-face-background 'pulse-highlight-face
                           (nth i neomacs-perf-workload--pulse-colors))
      (redisplay t)
      (setq neomacs-perf-workload--redisplay-count
            (1+ neomacs-perf-workload--redisplay-count))
      (unless (pos-visible-in-window-p (point-min))
        (error "cjk-font-lock-pulse redisplay did not display the CJK line"))
      (let ((ch (char-after (point-min))))
        (unless (and ch (>= ch #x3000))
          (error "cjk-font-lock-pulse window is not showing a CJK character, saw %s"
                 ch)))
      (setq steps (1+ steps)))
    (setq neomacs-perf-workload--cjk-displayed t)
    steps))

(defun neomacs-perf-workload--prepare-buffer (scenario)
  (cond
   ((equal scenario "startup")
    (fundamental-mode))
   ((equal scenario "process-output")
    ;; The workload spawns the subprocess itself, once per iteration.
    (fundamental-mode))
   ((equal scenario "process-output-carryover")
    ;; Precompute the 64 `<= PIPE_BUF' chunks and reference MD5 before the
    ;; timed window opens.
    (neomacs-perf-workload--prepare-carryover-stream)
    (fundamental-mode))
   ((equal scenario "file-open")
    ;; The workload opens the file itself, once per iteration, into a fresh
    ;; buffer -- so this one starts empty.
    (fundamental-mode))
   ((equal scenario "lsp-json-rpc")
    ;; Build the payload once: the workload measures the round trip, not the
    ;; construction of the object graph.
    (setq neomacs-perf-workload--lsp-payload
          (neomacs-perf-workload--lsp-message 120))
    (fundamental-mode))
   ((equal scenario "cjk-font-lock-pulse")
    ;; `with-temp-buffer' names this buffer " *temp*". font-core turns
    ;; font-lock off for a space-prefixed name. A visible name keeps it on
    ;; once the session is a GUI frame rather than --batch.
    (rename-buffer "cjk-font-lock-pulse" t)
    (neomacs-perf-workload--insert-cjk-buffer)
    (text-mode)
    ;; Face every character so font-lock, not only the pulse face, covers
    ;; the CJK run. The shared `font-lock-ensure' below this cond realizes it.
    (font-lock-add-keywords nil '(("." 0 font-lock-string-face)) 'set)
    (font-lock-mode 1)
    (unless font-lock-mode
      (error "cjk-font-lock-pulse left font-lock-mode off"))
    (pop-to-buffer (current-buffer))
    (goto-char (point-min))
    (let ((distinct (neomacs-perf-workload--cjk-distinct-count)))
      (unless (>= distinct 60)
        (error "cjk-font-lock-pulse buffer has %s distinct CJK characters, need 60"
               distinct))))
   ((equal scenario "org-editing")
    (require 'org)
    (dotimes (section 150)
      (insert (format "* TODO Section %d\n:PROPERTIES:\n:ID: item-%d\n:END:\n"
                      section section)
              "| Name | Value |\n|------+-------|\n| alpha | 1 |\n\n"))
    (org-mode))
   ((equal scenario "org-editing-heavy")
    (require 'org)
    (neomacs-perf-workload--insert-org-document 150)
    (org-mode))
   ((equal scenario "magit-status")
    (require 'magit)
    (magit-status-setup-buffer
     (neomacs-perf-workload--required-environment "NEOMACS_PERF_REPOSITORY")))
   ((equal scenario "magit-log-doubling")
    (require 'magit)
    ;; Keep these limits in step with MAGIT_LOG_INITIAL_LIMIT and
    ;; MAGIT_LOG_DOUBLINGS in magit_repository.rs.  The generated history has
    ;; exactly MAGIT_LOG_COMMITS commits, so the fifth doubling reaches all
    ;; of them.  Run from the prepared repository: the harness's process
    ;; current directory is the workspace checkout, which is neither the
    ;; fixture nor deterministic across runs.
    (let* ((repository
            (neomacs-perf-workload--required-environment
             "NEOMACS_PERF_REPOSITORY"))
           (default-directory (file-name-as-directory repository))
           (buffer (magit-log-all '("--graph" "-n1024" "--decorate"))))
      (when (buffer-live-p buffer)
        (set-buffer buffer))))
   (t
    (insert-file-contents
     (neomacs-perf-workload--required-environment "NEOMACS_PERF_SOURCE"))
    (emacs-lisp-mode)))
  (font-lock-ensure (point-min) (point-max)))

(defun neomacs-perf-workload--execute (scenario iterations)
  (let ((type-us 0) (comment-us 0) (kill-yank-us 0)
        (indent-us 0) (regex-us 0) (latencies nil)
        (mode-us 0) (fontify-us 0) (replace-us 0) (undo-redo-us 0)
        (isearch-us 0) (buffer-switch-us 0) (how-many-us 0) (motion-us 0)
        (bookkeeping-us 0) (excluded-cpu-us 0) (excluded-wall-us 0)
        (face-changes 0) (distinct-cjk 0)
        (process-filter-calls 0) (process-carryover-boundaries 0)
        (process-carryover-verified t)
        (neomacs-perf-workload--redisplay-count 0)
        (neomacs-perf-workload--cjk-displayed nil))
    (dotimes (_ iterations)
      ;; The snapshot and the restore below are the HARNESS's own work, not
      ;; the workload's, and they sit inside the window `elapsed-us' and
      ;; `elapsed-wall-us' measure.  Two whole-buffer
      ;; `buffer-substring-no-properties' calls plus an `equal' per iteration
      ;; is not free, and it is not charged equally to the two engines, so
      ;; report what it cost instead of leaving it folded invisibly into
      ;; every row's primary metric.
      (let* ((book-started (float-time))
             (text (buffer-substring-no-properties (point-min) (point-max)))
             (saved-point (point)))
        (setq bookkeeping-us
              (+ bookkeeping-us
                 (max 0 (round (* 1000000 (- (float-time) book-started))))))
        (pcase scenario
          ("editing-simulation"
           (setq mode-us (+ mode-us (neomacs-perf-workload--time
                                     #'emacs-lisp-mode))
                 fontify-us (+ fontify-us (neomacs-perf-workload--time
                                           (lambda ()
                                             (font-lock-ensure
                                              (point-min) (point-max)))))
                 regex-us (+ regex-us (neomacs-perf-workload--time
                                       #'neomacs-perf-workload--search-phase))
                 type-us (+ type-us (neomacs-perf-workload--time
                                     #'neomacs-perf-workload--type-phase))
                 replace-us (+ replace-us (neomacs-perf-workload--time
                                           #'neomacs-perf-workload--replace-phase))
                 indent-us (+ indent-us (neomacs-perf-workload--time
                                         #'neomacs-perf-workload--indent-phase))
                 kill-yank-us (+ kill-yank-us (neomacs-perf-workload--time
                                               #'neomacs-perf-workload--kill-yank-phase))
                 undo-redo-us (+ undo-redo-us (neomacs-perf-workload--time
                                               #'neomacs-perf-workload--undo-redo-phase))
                 isearch-us (+ isearch-us (neomacs-perf-workload--time
                                           #'neomacs-perf-workload--isearch-phase))
                 buffer-switch-us (+ buffer-switch-us (neomacs-perf-workload--time
                                                       #'neomacs-perf-workload--buffer-switch-phase))
                 comment-us (+ comment-us (neomacs-perf-workload--time
                                           #'neomacs-perf-workload--comment-phase))
                 how-many-us (+ how-many-us (neomacs-perf-workload--time
                                             #'neomacs-perf-workload--how-many-phase))
                 motion-us (+ motion-us (neomacs-perf-workload--time
                                         #'neomacs-perf-workload--motion-phase))))
          ("startup" (redisplay t))
          ("process-output"
           ;; Reading a subprocess's output: spawn, read, DECODE, insert.
           ;;
           ;; Every compilation, grep, and language-server session pays this
           ;; path, and no other row on the board touches it.  `call-process`
           ;; rather than an async filter because a benchmark has to be
           ;; deterministic -- it reaches the same decoder
           ;; (`decode_process_run_in_context`), which is what this row exists
           ;; to hold honest; it does not cover filter dispatch or partial-run
           ;; carryover (covered by `process-output-carryover').
           (let ((path (neomacs-perf-workload--required-environment
                        "NEOMACS_PERF_SOURCE")))
             (setq type-us
                   (+ type-us
                      (neomacs-perf-workload--time
                       (lambda ()
                         (with-temp-buffer
                           (call-process "cat" nil t nil path))))))))
          ("process-output-carryover"
           ;; Asynchronous pipe subprocess output through a Lisp `:filter',
           ;; exercising 63 deterministic UTF-8 and CRLF partial-run carryover
           ;; boundaries per iteration.
           (let (stats)
             (setq type-us
                   (+ type-us
                      (neomacs-perf-workload--time
                       (lambda ()
                         (setq stats
                               (neomacs-perf-workload--run-process-output-carryover))))))
             (setq process-filter-calls (+ process-filter-calls (nth 0 stats))
                   process-carryover-boundaries (+ process-carryover-boundaries (nth 1 stats))
                   process-carryover-verified (and process-carryover-verified (nth 2 stats)))))
          ("file-open"
           ;; Opening a file, split into the two halves that behave
           ;; differently, because a single number hides both.
           ;;
           ;; `insert-file-contents' is decode + buffer insert, and it is on
           ;; the path of EVERY file a session opens; no other row on the
           ;; board times it (large-file-editing loads its buffer before the
           ;; sampling window opens).  Fontification is the other half and is
           ;; large enough to bury it, so the two are timed apart.
           (let ((path (neomacs-perf-workload--required-environment
                        "NEOMACS_PERF_SOURCE")))
             (with-temp-buffer
               (setq type-us
                     (+ type-us
                        (neomacs-perf-workload--time
                         (lambda () (insert-file-contents path)))))
               (setq fontify-us
                     (+ fontify-us
                        (neomacs-perf-workload--time
                         (lambda ()
                           (emacs-lisp-mode)
                           ;; ONE SCREENFUL, not the whole buffer.  Opening a
                           ;; file does not fontify it -- `jit-lock' fontifies
                           ;; what a window shows and defers the rest, so
                           ;; `font-lock-ensure' over 252 KB would measure
                           ;; something no `find-file' performs, and at ~95x
                           ;; the decode it would bury the half of this row
                           ;; that nothing else on the board covers.
                           (font-lock-ensure
                            (point-min)
                            (save-excursion
                              (goto-char (point-min))
                              (forward-line 60)
                              (point))))))))))
          ("sustained-editing"
           (setq type-us (+ type-us (neomacs-perf-workload--time
                                     #'neomacs-perf-workload--single-edit-cycle))))
          ("lsp-json-rpc"
           ;; One jsonrpc round trip, the eglot per-keystroke path: serialize a
           ;; request and parse a server reply. Timed together because that is
           ;; how a session pays for them.
           (setq regex-us
                 (+ regex-us
                    (neomacs-perf-workload--time
                     (lambda ()
                       (let ((payload (json-serialize
                                       neomacs-perf-workload--lsp-payload
                                       :null-object nil :false-object :json-false)))
                         (json-parse-string payload :object-type 'plist
                                            :null-object nil
                                            :false-object :json-false)))))))
          ("gui-input-latency"
           (push (neomacs-perf-workload--latency-time
                  (lambda ()
                    (goto-char (point-max))
                    (let ((last-command-event ?x))
                      (call-interactively #'self-insert-command))
                    (font-lock-ensure (line-beginning-position) (line-end-position))
                    (redisplay t)))
                 latencies)
           (delete-char -1)
           (redisplay t))
          ((or "org-editing" "org-editing-heavy")
           (setq type-us (+ type-us (neomacs-perf-workload--time
                                     (lambda ()
                                       (goto-char (point-min))
                                       (re-search-forward "^\\* TODO ")
                                       (org-todo "DONE")
                                       (re-search-forward "^| Name |")
                                       (org-table-align)
                                       (font-lock-ensure
                                        (point-min) (point-max)))))))
          ("magit-status"
           (setq regex-us (+ regex-us (neomacs-perf-workload--time
                                       #'magit-refresh))))
          ("magit-log-doubling"
           ;; Keep these limits in step with MAGIT_LOG_INITIAL_LIMIT and
           ;; MAGIT_LOG_DOUBLINGS in magit_repository.rs.  When `--iterations'
           ;; is greater than 1, reset the log buffer back to `-n1024' between
           ;; iterations and exclude that reset's CPU and wall time from the
           ;; outer measurement window so iteration 2+ does not charge an extra
           ;; `magit-refresh' to the primary metric.
           (unless (member "-n1024" magit-buffer-log-args)
             (let ((reset-cpu-started (neomacs-perf-workload--cpu-us))
                   (reset-wall-started (float-time)))
               (setq magit-buffer-log-args '("--graph" "-n1024" "--decorate"))
               (magit-refresh)
               (goto-char (min saved-point (point-max)))
               (setq excluded-cpu-us
                     (+ excluded-cpu-us
                        (max 0 (- (neomacs-perf-workload--cpu-us)
                                  reset-cpu-started)))
                     excluded-wall-us
                     (+ excluded-wall-us
                        (max 0 (round (* 1000000
                                         (- (float-time)
                                            reset-wall-started))))))))
           (setq regex-us
                 (+ regex-us
                    (neomacs-perf-workload--time
                     (lambda ()
                       (dotimes (_ 5)
                         (magit-log-double-commit-limit)
                         ;; Batch redisplay is a no-op; a GUI run pays the
                         ;; user-visible paint of the growing 1.1 MB log.
                         (redisplay t))))))
           (unless (member "-n32768" magit-buffer-log-args)
             (error "magit-log-doubling ended with arguments %S"
                    magit-buffer-log-args))
           ;; The 32,768 lean fixture commits produce about 1.1 MB; the
           ;; initial 1,024-commit buffer is tens of kilobytes. The exact
           ;; final limit is checked above; this catches a wash that silently
           ;; stayed small.
           (unless (> (buffer-size) 1000000)
             (error "magit-log-doubling washed only %d bytes"
                    (buffer-size))))
          ("large-file-editing"
           (setq type-us (+ type-us (neomacs-perf-workload--time
                                     #'neomacs-perf-workload--type-phase))
                 regex-us (+ regex-us (neomacs-perf-workload--time
                                       #'neomacs-perf-workload--regex-phase))
                 motion-us (+ motion-us (neomacs-perf-workload--time
                                         #'neomacs-perf-workload--motion-phase))))
          ("indentation"
           (setq indent-us (+ indent-us (neomacs-perf-workload--time
                                         #'neomacs-perf-workload--indent-phase))))
          ("regex-search"
           (setq regex-us (+ regex-us (neomacs-perf-workload--time
                                       #'neomacs-perf-workload--regex-phase))))
          ("cjk-font-lock-pulse"
           (setq distinct-cjk (neomacs-perf-workload--cjk-distinct-count))
           (setq fontify-us
                 (+ fontify-us
                    (neomacs-perf-workload--time
                     (lambda ()
                       (setq face-changes
                             (+ face-changes
                                (neomacs-perf-workload--pulse-face-steps)))
                       (font-lock-ensure (point-min) (point-max)))))))
          (_ (error "unknown editor workload %S" scenario)))
        (let ((book-started (float-time)))
          (neomacs-perf-workload--restore text saved-point)
          (setq bookkeeping-us
                (+ bookkeeping-us
                   (max 0 (round (* 1000000 (- (float-time) book-started)))))))))
    `((bookkeeping . ,bookkeeping-us)
      (excluded-cpu . ,excluded-cpu-us)
      (excluded-wall . ,excluded-wall-us)
      (type . ,type-us)
      (comment . ,comment-us)
      (kill-yank . ,kill-yank-us)
      (indent . ,indent-us)
      (regex . ,regex-us)
      (latencies . ,(vconcat (nreverse latencies)))
      (mode . ,mode-us)
      (fontify . ,fontify-us)
      (replace . ,replace-us)
      (undo-redo . ,undo-redo-us)
      (isearch . ,isearch-us)
      (buffer-switch . ,buffer-switch-us)
      (how-many . ,how-many-us)
      (motion . ,motion-us)
      (face-changes . ,face-changes)
      (distinct-cjk . ,distinct-cjk)
      (redisplays . ,neomacs-perf-workload--redisplay-count)
      (cjk-displayed . ,neomacs-perf-workload--cjk-displayed)
      (process-filter-calls . ,process-filter-calls)
      (process-carryover-boundaries . ,process-carryover-boundaries)
      (process-carryover-verified . ,(and (equal scenario "process-output-carryover")
                                          process-carryover-verified)))))

(defun neomacs-perf-workload--lsp-message (count)
  "Build one `textDocument/publishDiagnostics' plist with COUNT diagnostics.

Shaped like what a language server actually sends -- nested ranges, a
message string per item, related information -- because payload SIZE and
SHAPE are what this workload exists to hold fixed.  A 1 KB sample measures
neither engine's JSON path: both complete it in tens of microseconds."
  (list :jsonrpc "2.0"
        :method "textDocument/publishDiagnostics"
        :params
        (list :uri "file:///tmp/neomacs-perf/main.cpp"
              :diagnostics
              (vconcat
               (let (items)
                 (dotimes (i count)
                   (push (list :range (list :start (list :line i :character 4)
                                            :end (list :line i :character 32))
                               :severity 1
                               :code "no_member"
                               :source "clang"
                               :message (format "no member named 'field_%d' in 'Widget'" i)
                               :relatedInformation
                               (vector (list :location
                                             (list :uri "file:///tmp/neomacs-perf/widget.h"
                                                   :range (list :start (list :line i :character 0)
                                                                :end (list :line i :character 9)))
                                             :message "declared here")))
                         items))
                 (nreverse items))))))

(defun neomacs-perf-workload--max-rss-kb ()
  "Peak resident set size in kB, or 0 where the kernel does not report it.
Both engines run the same code here, so the number is comparable."
  (if (file-readable-p "/proc/self/status")
      (with-temp-buffer
        (insert-file-contents "/proc/self/status")
        (goto-char (point-min))
        (if (re-search-forward "^VmHWM:[ \t]*\\([0-9]+\\)" nil t)
            (string-to-number (match-string 1))
          0))
    0))

(defun neomacs-perf-workload--write-result
    (path scenario status iterations elapsed-us elapsed-wall-us operation-count
          initial-checksum final-checksum point-restored expected-mode actual-mode
          phases gc-start-count gc-end-count gc-start-us gc-end-us error-message)
  (with-temp-file path
    (insert
     (json-serialize
      `((schema_version . 1) (scenario . ,scenario) (status . ,status)
        (iterations . ,iterations) (elapsed_us . ,elapsed-us)
        (elapsed_wall_us . ,elapsed-wall-us)
        (operation_count . ,operation-count)
        (initial_checksum . ,initial-checksum) (final_checksum . ,final-checksum)
        (point_restored . ,(if point-restored t :json-false))
        (expected_major_mode . ,expected-mode) (actual_major_mode . ,actual-mode)
        (type_phase_us . ,(alist-get 'type phases))
        (comment_phase_us . ,(alist-get 'comment phases))
        (kill_yank_phase_us . ,(alist-get 'kill-yank phases))
        (indent_phase_us . ,(alist-get 'indent phases))
        (regex_phase_us . ,(alist-get 'regex phases))
        (latency_samples_us . ,(alist-get 'latencies phases))
        (mode_phase_us . ,(alist-get 'mode phases))
        (fontify_phase_us . ,(alist-get 'fontify phases))
        (replace_phase_us . ,(alist-get 'replace phases))
        (undo_redo_phase_us . ,(alist-get 'undo-redo phases))
        (isearch_phase_us . ,(alist-get 'isearch phases))
        (buffer_switch_phase_us . ,(alist-get 'buffer-switch phases))
        (how_many_phase_us . ,(alist-get 'how-many phases))
        (motion_phase_us . ,(alist-get 'motion phases))
        (face_change_count . ,(or (alist-get 'face-changes phases) 0))
        (distinct_cjk . ,(or (alist-get 'distinct-cjk phases) 0))
        (redisplay_count . ,(or (alist-get 'redisplays phases) 0))
        (cjk_displayed . ,(if (alist-get 'cjk-displayed phases) t :json-false))
        (process_filter_calls . ,(or (alist-get 'process-filter-calls phases) 0))
        (process_carryover_boundaries . ,(or (alist-get 'process-carryover-boundaries phases) 0))
        (process_carryover_verified . ,(if (alist-get 'process-carryover-verified phases) t :json-false))
        ;; What the harness spent on its own snapshot/restore inside the
        ;; timed window, so a reader can tell the workload from the scaffold.
        (harness_bookkeeping_us . ,(alist-get 'bookkeeping phases))
        ;; Collection parity. Record the collection work each engine performs
        ;; inside the timed window so differing GC work remains visible.
        ;; These boundaries enclose the gate handshake as well as the loop.
        ;; The cumulative totals below include preparation and cannot explain
        ;; collection-sized variation in the edit-loop instruction count.
        (gcs_done_start . ,gc-start-count)
        (gcs_done_end . ,gc-end-count)
        (gcs_done_delta . ,(- gc-end-count gc-start-count))
        (gc_elapsed_us_start . ,gc-start-us)
        (gc_elapsed_us_end . ,gc-end-us)
        (gc_elapsed_us_delta . ,(- gc-end-us gc-start-us))
        (gcs_done . ,gcs-done)
        (gc_elapsed_us . ,(round (* 1000000 gc-elapsed)))
        (max_rss_kb . ,(neomacs-perf-workload--max-rss-kb))
        (error . ,error-message))
      :false-object :json-false :null-object nil))))

(defun neomacs-perf-workload--maybe-write-latency-trace ()
  "Write the per-keystroke latency decomposition, when one was collected.

One space-separated record per sample, in the order the keystrokes ran,
so a slow sample can be lined up against the frames around it."
  (let ((path (getenv "NEOMACS_PERF_LATENCY_TRACE_FILE")))
    (when (and path neomacs-perf-workload--latency-trace)
      (with-temp-file path
        (insert "wall_us cpu_us gcs gc_us start_us\n")
        (dolist (record (nreverse neomacs-perf-workload--latency-trace))
          (insert (format "%d %d %d %d %d\n" (nth 0 record) (nth 1 record)
                          (nth 2 record) (nth 3 record) (nth 4 record))))))))

(defun neomacs-perf-workload--write-gc-window
    (path scenario iterations before-enable after-enable
          before-disable after-disable enable-ack disable-ack)
  "Write invocation-local diagnostic metadata after sampling has stopped.

The four snapshots bracket both gate handshakes.  A reader may derive an
exact edit-loop GC delta only if both acknowledgements are true and neither
handshake changed `gcs-done'.  The file is not a scenario-result schema change."
  (with-temp-file path
    (insert
     (json-serialize
      `((schema . "t34-edit-loop-gc-window-v1")
        (scenario . ,scenario)
        (iterations . ,iterations)
        (editor_pid . ,(emacs-pid))
        (gc_window . ((scope . "acknowledged-enable-to-disable")
                      (before_enable . ,before-enable)
                      (after_enable . ,after-enable)
                      (before_disable . ,before-disable)
                      (after_disable . ,after-disable)
                      (enable_ack . ,(if enable-ack t :json-false))
                      (disable_ack . ,(if disable-ack t :json-false)))))
      :false-object :json-false :null-object nil))))

(defun neomacs-perf-workload--maybe-release-startup-gc-ceiling ()
  "Lift Neomacs' startup GC ceiling before measuring, when asked.

Neomacs caps its GC allocation interval at 4 MB while
`neomacs--startup-gc-ceiling-active' is set, and releases it 30 seconds
after startup settles.  Every workload here finishes well inside that
window -- gui-input-latency takes about 1.2 seconds -- so by default these
rows measure the STARTUP collection policy rather than the steady-state
one a user's session runs under.  Setting
NEOMACS_PERF_RELEASE_STARTUP_GC_CEILING=1 measures the other side of that.
GNU has no such variable and ignores this."
  (when (and (equal (getenv "NEOMACS_PERF_RELEASE_STARTUP_GC_CEILING") "1")
             (boundp 'neomacs--startup-gc-ceiling-active))
    (setq neomacs--startup-gc-ceiling-active nil)))

(defun neomacs-perf-workload--prepare-sampling ()
  "Realize the display and collect garbage before sampling begins."
  ;; GNU runs the zero-delay workload timer before the initial preliminary
  ;; redisplay. Realize the first frame's faces here so cold display setup
  ;; stays outside every workload's sampling gate.
  (redisplay t)
  (garbage-collect))

(defun neomacs-perf-workload--run-with-gc-window (gc-window-path)
  "Run the unchanged workload with invocation-local sampling GC snapshots.

All added state is lexical and owned by this invocation.  The existing
controller owns the gate and its acknowledgement; this function adds no
shared cache, Lisp pointer publication, or mutator-thread-local storage.
`gcs-done' is observed as the existing process aggregate, so simultaneous
mutators are reflected in that aggregate rather than attributed to one
mutator.  A capture has one owner of its existing sampling gate."
  (neomacs-perf-workload--maybe-release-startup-gc-ceiling)
  (let* ((scenario (neomacs-perf-workload--required-environment "NEOMACS_PERF_WORKLOAD"))
         (iterations (string-to-number
                      (neomacs-perf-workload--required-environment
                       "NEOMACS_PERF_ITERATIONS")))
         ;; This fixture-only knob is read once, before preparation. Other
         ;; scenarios never read it; only exact "on" enables the variant.
         (sustained-visible
          (and (equal scenario "sustained-editing")
               (equal (getenv "NEOMACS_PERF_SUSTAINED_VISIBLE") "on")))
         (sustained-visible-proof nil)
         (result-path (neomacs-perf-workload--required-environment
                       "NEOMACS_PERF_RESULT"))
         (sentinel-path (neomacs-perf-workload--required-environment "SENTINEL"))
         (gc-before-enable nil) (gc-after-enable nil)
         (gc-before-disable nil) (gc-after-disable nil)
         (gc-enable-ack nil) (gc-disable-ack nil)
         (status "error") (error-message nil) (exit-code 2)
         (elapsed-us 0) (elapsed-wall-us 0)
         (gc-start-count 0) (gc-end-count 0)
         (gc-start-us 0) (gc-end-us 0)
         (initial-checksum "") (final-checksum "")
         (initial-point 1) (point-restored nil) (expected-mode "")
         (actual-mode "")
         (phases '((bookkeeping . 0) (type . 0) (comment . 0) (kill-yank . 0)
                   (indent . 0) (regex . 0) (latencies . [])
                   (mode . 0) (fontify . 0) (replace . 0)
                   (undo-redo . 0) (isearch . 0) (buffer-switch . 0)
                   (how-many . 0) (motion . 0))))
    (condition-case error-data
        (if sustained-visible
            (let* ((visible-window (selected-window))
                   (previous-buffer (window-buffer visible-window))
                   ;; Match with-temp-buffer's inhibited buffer hooks.
                   (visible-buffer (generate-new-buffer " *temp*" t)))
              (unwind-protect
                  (progn
                    ;; Restore the old windows before the outer cleanup kills
                    ;; the temporarily displayed buffer, including on errors.
                    (save-window-excursion
                      (with-current-buffer visible-buffer
                        (neomacs-perf-workload--prepare-buffer scenario)
                        ;; Display the edited buffer and settle the selected viewport before
                        ;; collection or counters begin. This setup is specific to ON.
                        (set-window-buffer visible-window (current-buffer))
                        (neomacs-perf-workload--warm-sustained-visible)
                        (setq sustained-visible-proof
                              `((review_edit_case . ,(or neomacs-perf-workload--sustained-edit-case "off"))
                                (text_scale_amount . ,(if (boundp 'text-scale-mode-amount) text-scale-mode-amount 0))
                                (window_live_before . ,(if (window-live-p visible-window) t :json-false))
                                (selected_window_before . ,(if (eq visible-window (selected-window)) t :json-false))
                                (window_buffer_matches_before . ,(if (eq (window-buffer visible-window) (current-buffer)) t :json-false))
                                (point_visible_before . ,(if (pos-visible-in-window-p (point) visible-window) t :json-false))
                                (point_before . ,(point))))
                        (unless (and (window-live-p visible-window)
                                     (eq visible-window (selected-window))
                                     (eq (window-buffer visible-window) (current-buffer))
                                     (pos-visible-in-window-p (point) visible-window))
                          (error "visible sustained fixture did not display its edited buffer"))
                        (setq expected-mode (symbol-name major-mode)
                              initial-checksum (neomacs-perf-workload--checksum)
                              initial-point (point))
                        (neomacs-perf-workload--prepare-sampling)
                        (setq gc-start-count gcs-done
                              gc-end-count gc-start-count
                              gc-start-us (round (* 1000000 gc-elapsed))
                              gc-end-us gc-start-us)
                        (setq gc-before-enable gcs-done)
                        (setq gc-enable-ack
                              (neomacs-perf-workload--sampling-command-ack "enable"))
                        (setq gc-after-enable gcs-done)
                        (let ((started (neomacs-perf-workload--cpu-us))
                              (wall-started (float-time)))
                          (unwind-protect
                              (setq phases (neomacs-perf-workload--execute scenario iterations)
                                    elapsed-us
                                    (max 1 (- (- (neomacs-perf-workload--cpu-us) started)
                                              (or (alist-get 'excluded-cpu phases) 0)))
                                    elapsed-wall-us
                                    (max 1 (- (round (* 1000000 (- (float-time) wall-started)))
                                              (or (alist-get 'excluded-wall phases) 0))))
                            (setq gc-before-disable gcs-done)
                            (setq gc-disable-ack
                                  (neomacs-perf-workload--sampling-command-ack "disable"))
                            (setq gc-after-disable gcs-done)
                            (setq gc-end-count gcs-done
                                  gc-end-us (round (* 1000000 gc-elapsed)))))
                        ;; Read boundary evidence only after counters were disabled.
                        (setq sustained-visible-proof
                              (append sustained-visible-proof
                                      `((window_live_after . ,(if (window-live-p visible-window) t :json-false))
                                        (selected_window_after . ,(if (eq visible-window (selected-window)) t :json-false))
                                        (window_buffer_matches_after . ,(if (eq (window-buffer visible-window) (current-buffer)) t :json-false))
                                        (point_visible_after . ,(if (pos-visible-in-window-p (point) visible-window) t :json-false))
                                        (point_after . ,(point)))))
                        (unless (and (window-live-p visible-window)
                                     (eq visible-window (selected-window))
                                     (eq (window-buffer visible-window) (current-buffer))
                                     (pos-visible-in-window-p (point) visible-window))
                          (error "visible sustained fixture lost its edited window"))
                        (setq final-checksum (neomacs-perf-workload--checksum)
                              point-restored (= (point) initial-point)
                              actual-mode (symbol-name major-mode))))
                    (unless (and (window-live-p visible-window)
                                 (eq visible-window (selected-window))
                                 (eq (window-buffer visible-window) previous-buffer))
                      (error "visible sustained fixture did not restore its window"))
                    (setq sustained-visible-proof
                          (append sustained-visible-proof
                                  '((window_configuration_restored . t)))))
                (when (buffer-live-p visible-buffer)
                  (kill-buffer visible-buffer))
                (setq sustained-visible-proof
                      (append sustained-visible-proof
                              `((temporary_buffer_killed . ,(if (buffer-live-p visible-buffer) :json-false t))))))
              (when (buffer-live-p visible-buffer)
                (error "visible sustained fixture did not kill its temporary buffer"))
              (setq status "ok" exit-code 0))
        (with-temp-buffer
          (neomacs-perf-workload--prepare-buffer scenario)
          (setq expected-mode (symbol-name major-mode)
                initial-checksum (neomacs-perf-workload--checksum)
                initial-point (point))
          (neomacs-perf-workload--prepare-sampling)
          (setq gc-start-count gcs-done
                gc-end-count gc-start-count
                gc-start-us (round (* 1000000 gc-elapsed))
                gc-end-us gc-start-us)
          (setq gc-before-enable gcs-done)
          (setq gc-enable-ack
                (neomacs-perf-workload--sampling-command-ack "enable"))
          (setq gc-after-enable gcs-done)
          (let ((started (neomacs-perf-workload--cpu-us))
                (wall-started (float-time)))
            (unwind-protect
                (setq phases (neomacs-perf-workload--execute scenario iterations)
                      elapsed-us
                      (max 1 (- (- (neomacs-perf-workload--cpu-us) started)
                                (or (alist-get 'excluded-cpu phases) 0)))
                      elapsed-wall-us
                      (max 1 (- (round (* 1000000 (- (float-time) wall-started)))
                                (or (alist-get 'excluded-wall phases) 0))))
              (setq gc-before-disable gcs-done)
              (setq gc-disable-ack
                    (neomacs-perf-workload--sampling-command-ack "disable"))
              (setq gc-after-disable gcs-done)
              (setq gc-end-count gcs-done
                    gc-end-us (round (* 1000000 gc-elapsed)))))
          (setq final-checksum (neomacs-perf-workload--checksum)
                point-restored (= (point) initial-point)
                actual-mode (symbol-name major-mode)
                status "ok" exit-code 0)))
      (error
       (setq error-message (error-message-string error-data))
       (message "%s failed: %s" scenario error-message)))
    (when (processp neomacs-perf-workload--gate-process)
      (delete-process neomacs-perf-workload--gate-process))
    (when sustained-visible
      ;; Result wire fields are strict. Keep its schema unchanged and record
      ;; ON-only boundary/lifecycle proof beside scenario-result.json instead.
      (with-temp-file (concat result-path ".visible-window.json")
        (insert
         (json-serialize
          (append `((schema_version . 1)
                    (scenario . "sustained-editing")
                    (knob . "NEOMACS_PERF_SUSTAINED_VISIBLE")
                    (value . "on") (status . ,status)
                    (error . ,error-message))
                  sustained-visible-proof)
          :false-object :json-false :null-object nil))))
    (neomacs-perf-workload--write-result
     result-path scenario status iterations elapsed-us elapsed-wall-us iterations
     initial-checksum final-checksum point-restored expected-mode actual-mode phases
     gc-start-count gc-end-count gc-start-us gc-end-us error-message)
    (neomacs-perf-workload--maybe-write-latency-trace)
    (neomacs-perf-workload--write-gc-window
     gc-window-path scenario iterations gc-before-enable gc-after-enable
     gc-before-disable gc-after-disable gc-enable-ack gc-disable-ack)
    (write-region "done\n" nil sentinel-path nil 'silent)
    (kill-emacs exit-code)))

(defun neomacs-perf-workload--run ()
  (neomacs-perf-workload--maybe-release-startup-gc-ceiling)
  (let* ((scenario (neomacs-perf-workload--required-environment "NEOMACS_PERF_WORKLOAD"))
         (iterations (string-to-number
                      (neomacs-perf-workload--required-environment
                       "NEOMACS_PERF_ITERATIONS")))
         ;; This fixture-only knob is read once, before preparation. Other
         ;; scenarios never read it; only exact "on" enables the variant.
         (sustained-visible
          (and (equal scenario "sustained-editing")
               (equal (getenv "NEOMACS_PERF_SUSTAINED_VISIBLE") "on")))
         (sustained-visible-proof nil)
         (result-path (neomacs-perf-workload--required-environment
                       "NEOMACS_PERF_RESULT"))
         (sentinel-path (neomacs-perf-workload--required-environment "SENTINEL"))
         (status "error") (error-message nil) (exit-code 2)
         (elapsed-us 0) (elapsed-wall-us 0)
         (gc-start-count 0) (gc-end-count 0)
         (gc-start-us 0) (gc-end-us 0)
         (initial-checksum "") (final-checksum "")
         (initial-point 1) (point-restored nil) (expected-mode "")
         (actual-mode "")
         (phases '((bookkeeping . 0) (type . 0) (comment . 0) (kill-yank . 0)
                   (indent . 0) (regex . 0) (latencies . [])
                   (mode . 0) (fontify . 0) (replace . 0)
                   (undo-redo . 0) (isearch . 0) (buffer-switch . 0)
                   (how-many . 0) (motion . 0))))
    (condition-case error-data
        (if sustained-visible
            (let* ((visible-window (selected-window))
                   (previous-buffer (window-buffer visible-window))
                   ;; Match with-temp-buffer's inhibited buffer hooks.
                   (visible-buffer (generate-new-buffer " *temp*" t)))
              (unwind-protect
                  (progn
                    ;; Restore the old windows before the outer cleanup kills
                    ;; the temporarily displayed buffer, including on errors.
                    (save-window-excursion
                      (with-current-buffer visible-buffer
                        (neomacs-perf-workload--prepare-buffer scenario)
                        ;; Display the edited buffer and settle the selected viewport before
                        ;; collection or counters begin. This setup is specific to ON.
                        (set-window-buffer visible-window (current-buffer))
                        (neomacs-perf-workload--warm-sustained-visible)
                        (setq sustained-visible-proof
                              `((review_edit_case . ,(or neomacs-perf-workload--sustained-edit-case "off"))
                                (text_scale_amount . ,(if (boundp 'text-scale-mode-amount) text-scale-mode-amount 0))
                                (window_live_before . ,(if (window-live-p visible-window) t :json-false))
                                (selected_window_before . ,(if (eq visible-window (selected-window)) t :json-false))
                                (window_buffer_matches_before . ,(if (eq (window-buffer visible-window) (current-buffer)) t :json-false))
                                (point_visible_before . ,(if (pos-visible-in-window-p (point) visible-window) t :json-false))
                                (point_before . ,(point))))
                        (unless (and (window-live-p visible-window)
                                     (eq visible-window (selected-window))
                                     (eq (window-buffer visible-window) (current-buffer))
                                     (pos-visible-in-window-p (point) visible-window))
                          (error "visible sustained fixture did not display its edited buffer"))
                        (setq expected-mode (symbol-name major-mode)
                              initial-checksum (neomacs-perf-workload--checksum)
                              initial-point (point))
                        (neomacs-perf-workload--prepare-sampling)
                        (setq gc-start-count gcs-done
                              gc-end-count gc-start-count
                              gc-start-us (round (* 1000000 gc-elapsed))
                              gc-end-us gc-start-us)
                        (neomacs-perf-workload--sampling-command "enable")
                        (let ((started (neomacs-perf-workload--cpu-us))
                              (wall-started (float-time)))
                          (unwind-protect
                              (setq phases (neomacs-perf-workload--execute scenario iterations)
                                    elapsed-us
                                    (max 1 (- (- (neomacs-perf-workload--cpu-us) started)
                                              (or (alist-get 'excluded-cpu phases) 0)))
                                    elapsed-wall-us
                                    (max 1 (- (round (* 1000000 (- (float-time) wall-started)))
                                              (or (alist-get 'excluded-wall phases) 0))))
                            (neomacs-perf-workload--sampling-command "disable")
                            (setq gc-end-count gcs-done
                                  gc-end-us (round (* 1000000 gc-elapsed)))))
                        ;; Read boundary evidence only after counters were disabled.
                        (setq sustained-visible-proof
                              (append sustained-visible-proof
                                      `((window_live_after . ,(if (window-live-p visible-window) t :json-false))
                                        (selected_window_after . ,(if (eq visible-window (selected-window)) t :json-false))
                                        (window_buffer_matches_after . ,(if (eq (window-buffer visible-window) (current-buffer)) t :json-false))
                                        (point_visible_after . ,(if (pos-visible-in-window-p (point) visible-window) t :json-false))
                                        (point_after . ,(point)))))
                        (unless (and (window-live-p visible-window)
                                     (eq visible-window (selected-window))
                                     (eq (window-buffer visible-window) (current-buffer))
                                     (pos-visible-in-window-p (point) visible-window))
                          (error "visible sustained fixture lost its edited window"))
                        (setq final-checksum (neomacs-perf-workload--checksum)
                              point-restored (= (point) initial-point)
                              actual-mode (symbol-name major-mode))))
                    (unless (and (window-live-p visible-window)
                                 (eq visible-window (selected-window))
                                 (eq (window-buffer visible-window) previous-buffer))
                      (error "visible sustained fixture did not restore its window"))
                    (setq sustained-visible-proof
                          (append sustained-visible-proof
                                  '((window_configuration_restored . t)))))
                (when (buffer-live-p visible-buffer)
                  (kill-buffer visible-buffer))
                (setq sustained-visible-proof
                      (append sustained-visible-proof
                              `((temporary_buffer_killed . ,(if (buffer-live-p visible-buffer) :json-false t))))))
              (when (buffer-live-p visible-buffer)
                (error "visible sustained fixture did not kill its temporary buffer"))
              (setq status "ok" exit-code 0))
        (with-temp-buffer
          (neomacs-perf-workload--prepare-buffer scenario)
          (setq expected-mode (symbol-name major-mode)
                initial-checksum (neomacs-perf-workload--checksum)
                initial-point (point))
          (neomacs-perf-workload--prepare-sampling)
          (setq gc-start-count gcs-done
                gc-end-count gc-start-count
                gc-start-us (round (* 1000000 gc-elapsed))
                gc-end-us gc-start-us)
          (neomacs-perf-workload--sampling-command "enable")
          (let ((started (neomacs-perf-workload--cpu-us))
                (wall-started (float-time)))
            (unwind-protect
                (setq phases (neomacs-perf-workload--execute scenario iterations)
                      elapsed-us
                      (max 1 (- (- (neomacs-perf-workload--cpu-us) started)
                                (or (alist-get 'excluded-cpu phases) 0)))
                      elapsed-wall-us
                      (max 1 (- (round (* 1000000 (- (float-time) wall-started)))
                                (or (alist-get 'excluded-wall phases) 0))))
              (neomacs-perf-workload--sampling-command "disable")
              (setq gc-end-count gcs-done
                    gc-end-us (round (* 1000000 gc-elapsed)))))
          (setq final-checksum (neomacs-perf-workload--checksum)
                point-restored (= (point) initial-point)
                actual-mode (symbol-name major-mode)
                status "ok" exit-code 0)))
      (error
       (setq error-message (error-message-string error-data))
       (message "%s failed: %s" scenario error-message)))
    (when (processp neomacs-perf-workload--gate-process)
      (delete-process neomacs-perf-workload--gate-process))
    (when sustained-visible
      ;; Result wire fields are strict. Keep its schema unchanged and record
      ;; ON-only boundary/lifecycle proof beside scenario-result.json instead.
      (with-temp-file (concat result-path ".visible-window.json")
        (insert
         (json-serialize
          (append `((schema_version . 1)
                    (scenario . "sustained-editing")
                    (knob . "NEOMACS_PERF_SUSTAINED_VISIBLE")
                    (value . "on") (status . ,status)
                    (error . ,error-message))
                  sustained-visible-proof)
          :false-object :json-false :null-object nil))))
    (neomacs-perf-workload--write-result
     result-path scenario status iterations elapsed-us elapsed-wall-us iterations
     initial-checksum final-checksum point-restored expected-mode actual-mode phases
     gc-start-count gc-end-count gc-start-us gc-end-us error-message)
    (neomacs-perf-workload--maybe-write-latency-trace)
    (write-region "done\n" nil sentinel-path nil 'silent)
    (kill-emacs exit-code)))

;; Read the diagnostic once for this fixture process.  With it absent, the
;; ordinary entry form and timed run remain literal copies of main.
(let ((gc-window-path (getenv "NEOMACS_PERF_GC_WINDOW_FILE")))
  (if gc-window-path
      (if noninteractive
          (neomacs-perf-workload--run-with-gc-window gc-window-path)
        (run-at-time 0 nil #'neomacs-perf-workload--run-with-gc-window
                     gc-window-path))
(if noninteractive
    (neomacs-perf-workload--run)
  (run-at-time 0 nil #'neomacs-perf-workload--run))
))
;;; editor-workloads.el ends here
