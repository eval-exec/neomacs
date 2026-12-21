;;; scale-stress.el --- ordinary editing at extreme input sizes -*- lexical-binding: t; -*-

;; Ports of the batch workloads Romacs published in its `doc/benchmarks.md'
;; ("Editing at scale", December 2026), which compared Romacs, GNU Emacs 31.1
;; and Neomacs 0.0.22.  Each row is an ordinary editing primitive -- line
;; motion, button motion, a property query, an LSP range conversion, an Org
;; element query, column computation, a Dired listing -- applied to an input
;; large enough that an O(n) step inside the primitive costs seconds.
;;
;; WHY THESE ROWS EXIST.  Like `elisp-benchmarks.el', WE DID NOT DESIGN THE
;; WORKLOADS.  The in-house rows model realistic sessions (magit, LSP typing,
;; scrolling) and never reach these sizes, which is exactly where the
;; published comparison found Neomacs slowest -- up to 6.6x behind GNU on the
;; JSON Lines row -- with no row on this board able to see it.
;;
;; WHERE THIS PORT DIFFERS FROM THE PUBLISHED RUNS.  Read before comparing a
;; number from here with one from that page:
;;   - The Eglot rows synthesize their 19,108,949-character ASCII buffer; the
;;     published run used a minified Shiki bundle that is not redistributed
;;     here.  Line lengths, symbol count and range placement follow the page.
;;   - The ORG-NEWS rows read this repository's `etc/ORG-NEWS', whose size
;;     differs from GNU 31.1's copy (the input digest is recorded in the
;;     provenance manifest).
;;   - The Dired row lists 5,000 files in the harness TMPDIR, not tmpfs.
;;   - `scale-fold-motion-backward' is not from the page.  It replays the fold
;;     with `previous-line', because the page's on-screen fold measured a
;;     33x down/up asymmetry for Neomacs that only a backward row can see.
;;
;; THE CONTRACT.  Every row prepares its input once, outside the measurement
;; window, runs its operation ITERATIONS times inside one acknowledged
;; sampling interval, and checks every answer against a value derived from
;; how the input was built.  Untimed resets between iterations are excluded
;; from the CPU and wall timers (hardware counters, which see one interval,
;; still include them; each reset is a few small deletions).  Every iteration
;; must return the same answers; their SHA-256 is reported so two editors'
;; results can be compared directly.

(require 'cl-lib)
(require 'json)

;;;; Sampling gate (same protocol as editor-workloads.el)

(defvar neomacs-perf-scale--gate-process nil)
(defvar neomacs-perf-scale--gate-response "")

(defun neomacs-perf-scale--gate-filter (_process output)
  (setq neomacs-perf-scale--gate-response
        (concat neomacs-perf-scale--gate-response output)))

(defun neomacs-perf-scale--sampling-command (command)
  (let ((port-text (getenv "NEOMACS_PERF_GATE_PORT")))
    (when port-text
      (unless (process-live-p neomacs-perf-scale--gate-process)
        (setq neomacs-perf-scale--gate-process
              (make-network-process
               :name "neomacs-perf-scale-gate"
               :family 'ipv4 :host "127.0.0.1"
               :service (string-to-number port-text)
               :coding 'binary :noquery t
               :filter #'neomacs-perf-scale--gate-filter)))
      (setq neomacs-perf-scale--gate-response "")
      (process-send-string neomacs-perf-scale--gate-process
                           (concat command "\n"))
      (let ((deadline (+ (float-time) 30.0)))
        (while (and (not (string-suffix-p "\n" neomacs-perf-scale--gate-response))
                    (< (float-time) deadline))
          (unless (process-live-p neomacs-perf-scale--gate-process)
            (error "performance gate disconnected during %s" command))
          (accept-process-output neomacs-perf-scale--gate-process 0.05 nil 1)))
      (unless (equal neomacs-perf-scale--gate-response "ack\n")
        (error "performance gate rejected %s: %S"
               command neomacs-perf-scale--gate-response)))))

(defun neomacs-perf-scale--close-gate ()
  (when (processp neomacs-perf-scale--gate-process)
    (delete-process neomacs-perf-scale--gate-process)
    (setq neomacs-perf-scale--gate-process nil)))

(defun neomacs-perf-scale--required-environment (name)
  (or (getenv name)
      (error "required performance environment variable %s is absent" name)))

(defun neomacs-perf-scale--cpu-us ()
  "Process CPU time in microseconds, scaled by the HZ `current-cpu-time' reports."
  (let ((cpu (current-cpu-time)))
    (/ (* 1000000 (car cpu)) (cdr cpu))))

(defun neomacs-perf-scale--check (condition format-string &rest arguments)
  (unless condition
    (apply #'error (concat "scale-stress answer check failed: " format-string)
           arguments)))

(defun neomacs-perf-scale--repeat (string count)
  "Return STRING repeated COUNT times, by doubling."
  (let ((chunks nil) (s string) (left count))
    (while (> left 0)
      (when (= (logand left 1) 1) (push s chunks))
      (setq left (ash left -1))
      (when (> left 0) (setq s (concat s s))))
    (apply #'concat chunks)))

(defun neomacs-perf-scale--fresh-buffer (name)
  (let ((buffer (generate-new-buffer name)))
    (with-current-buffer buffer (buffer-disable-undo))
    buffer))

;;;; Folded logs

(defconst neomacs-perf-scale--fold-lines 250000)
(defconst neomacs-perf-scale--fold-line "14:00:00 INFO worker-01 handled job\n")

(defun neomacs-perf-scale--fold-prepare (styled)
  "Two headings with 250,000 log lines apiece, each body hidden by one
`invisible' property starting at the heading's newline; STYLED alternates
bold and italic faces over successive lines."
  (let* ((buffer (neomacs-perf-scale--fresh-buffer " *scale-fold*"))
         (n neomacs-perf-scale--fold-lines)
         (line neomacs-perf-scale--fold-line)
         (width (length line))
         (stride (+ (length "* Stage 01\n") (* n width))))
    (with-current-buffer buffer
      (setq-local truncate-lines t)
      (dolist (heading '("* Stage 01\n" "* Stage 02\n"))
        (insert heading)
        (let ((beg (1- (point))) (p (point)))
          (insert (neomacs-perf-scale--repeat line n))
          (when styled
            (dotimes (i n)
              (put-text-property p (+ p width) 'face
                                 (if (zerop (% i 2)) 'bold 'italic))
              (setq p (+ p width))))
          (put-text-property beg (1- (point)) 'invisible t)))
      (insert "* Summary\n")
      (goto-char (point-min)))
    (list :buffer buffer
          :stride stride
          :down (list (1+ stride) (1+ (* 2 stride)))
          :up (list (1+ stride) 1))))

(defun neomacs-perf-scale--fold-run (state direction)
  "48 line moves in DIRECTION, resetting after every second move."
  (with-current-buffer (plist-get state :buffer)
    (let* ((origin (if (eq direction 'down)
                       (point-min)
                     (1+ (* 2 (plist-get state :stride)))))
           (k 0) (step 0) points)
      (goto-char origin)
      (while (< k 48)
        (when (= step 2) (goto-char origin) (setq step 0))
        (if (eq direction 'down) (next-line 1) (previous-line 1))
        (push (point) points)
        (setq k (1+ k) step (1+ step)))
      (nreverse points))))

(defun neomacs-perf-scale--fold-verify (state direction answers)
  (let ((expected (apply #'append
                         (make-list 24 (plist-get state (if (eq direction 'down)
                                                            :down :up))))))
    (neomacs-perf-scale--check (equal answers expected)
                               "fold %s landed at %S, expected %S"
                               direction (seq-take answers 4) (seq-take expected 4))))

;;;; Buttons and overlays

(defconst neomacs-perf-scale--first-url "https://example.invalid/build/start")
(defconst neomacs-perf-scale--last-url "https://example.invalid/build/end")

(put 'neomacs-perf-scale-overlay-category 'face 'bold)

(defun neomacs-perf-scale--buttons-prepare (lines property)
  "A build log of LINES lines with a URL button at either end.  Every line
carries its own 24-character overlay whose PROPERTY is `face' (a direct
face) or `category' (a symbol whose plist supplies the face)."
  (let ((buffer (neomacs-perf-scale--fresh-buffer " *scale-buttons*"))
        first-button last-button near-start near-end)
    (with-current-buffer buffer
      (setq first-button (point))
      (insert-text-button neomacs-perf-scale--first-url)
      (insert "\n")
      (setq near-start (point))
      (dotimes (i lines)
        (let ((bol (point)))
          (insert (format "[%06d] compile unit %06d ok\n" i i))
          (let ((overlay (make-overlay bol (+ bol 24))))
            (if (eq property 'face)
                (overlay-put overlay 'face 'bold)
              (overlay-put overlay 'category 'neomacs-perf-scale-overlay-category)))))
      ;; The last line start before the closing button.
      (setq near-end (save-excursion (forward-line -1) (point)))
      (setq last-button (point))
      (insert-text-button neomacs-perf-scale--last-url)
      (insert "\n"))
    (list :buffer buffer :lines lines
          :first first-button :last last-button
          :near-start near-start :near-end near-end)))

(defun neomacs-perf-scale--buttons-run (state)
  "Alternate `forward-button' from near the start (crossing every overlay
to the closing button) and `backward-button' from near the end, 64 times."
  (with-current-buffer (plist-get state :buffer)
    (let (answers)
      (dotimes (i 64)
        (if (zerop (% i 2))
            (progn (goto-char (plist-get state :near-start))
                   (forward-button 1))
          (goto-char (plist-get state :near-end))
          (backward-button 1))
        (push (cons (point) (button-label (button-at (point)))) answers))
      (nreverse answers))))

(defun neomacs-perf-scale--buttons-verify (state answers)
  (with-current-buffer (plist-get state :buffer)
    (neomacs-perf-scale--check
     (= (length (overlays-in (point-min) (point-max))) (plist-get state :lines))
     "overlay count changed to %d" (length (overlays-in (point-min) (point-max)))))
  (let ((index 0))
    (dolist (answer answers)
      (let ((expected (if (zerop (% index 2))
                          (cons (plist-get state :last) neomacs-perf-scale--last-url)
                        (cons (plist-get state :first) neomacs-perf-scale--first-url))))
        (neomacs-perf-scale--check (equal answer expected)
                                   "button jump %d returned %S, expected %S"
                                   index answer expected))
      (setq index (1+ index)))))

(defun neomacs-perf-scale--property-change-prepare ()
  "10,000 lines of 10 characters; a bold overlay starts every 11 characters
and spans up to 175, so every position sits under up to 16 overlays."
  (let ((buffer (neomacs-perf-scale--fresh-buffer " *scale-overlap*")))
    (with-current-buffer buffer
      (insert (neomacs-perf-scale--repeat "abcdefghij\n" 10000))
      (dotimes (i 10000)
        (let ((start (1+ (* 11 i))))
          (overlay-put (make-overlay start (min (point-max) (+ start 175)))
                       'face 'bold))))
    (list :buffer buffer)))

(defun neomacs-perf-scale--property-change-run (state)
  (with-current-buffer (plist-get state :buffer)
    (let (answers)
      (dotimes (_ 256)
        (push (next-single-char-property-change 1 'invisible) answers))
      answers)))

(defun neomacs-perf-scale--property-change-face-run (state)
  "Query `face', which every overlay carries, so no presence summary can
prove the answer: each query must visit every overlay boundary to 110001."
  (with-current-buffer (plist-get state :buffer)
    (let (answers)
      (dotimes (_ 16)
        (push (next-single-char-property-change 1 'face) answers))
      answers)))

(defun neomacs-perf-scale--property-change-verify (state answers)
  (with-current-buffer (plist-get state :buffer)
    (neomacs-perf-scale--check (= (point-max) 110001)
                               "buffer end is %d" (point-max))
    (neomacs-perf-scale--check (cl-every (lambda (a) (= a 110001)) answers)
                               "query returned %S" (cl-remove 110001 answers))))

;;;; Eglot range conversion and Imenu

(defconst neomacs-perf-scale--eglot-total-chars 19108949)
(defconst neomacs-perf-scale--eglot-final-line-chars 10007192)
(defconst neomacs-perf-scale--eglot-snippet
  "function r(e,t){return e.map(n=>t(n)).filter(Boolean)};var o=r([1,2],a=>a*2);")

(defconst neomacs-perf-scale--eglot-symbols
  ;; NAME KIND COLUMNS-BACK-FROM-END-OF-FINAL-LINE LENGTH, in the shape of
  ;; the page's sample: the last class, its three members, then the last
  ;; six variable declarators.  Kinds are LSP SymbolKind numbers.
  '(("Parser" 5 9000 1800
     (("constructor" 9 8900 400)
      ("parseStatement" 6 8400 600)
      ("finishNode" 6 7700 300)))
    ("tokTypes" 13 6000 40)
    ("keywords" 13 5000 40)
    ("reserved" 13 4000 40)
    ("lineBreak" 13 3000 40)
    ("nonASCII" 13 2000 40)
    ("version" 13 1000 40)))

(defun neomacs-perf-scale--eglot-prepare ()
  "A 19,108,949-character ASCII buffer whose final line holds 10,007,192
characters, like a minified bundle's.  Symbol ranges sit near its end."
  (require 'eglot)
  (let* ((buffer (neomacs-perf-scale--fresh-buffer " *scale-eglot*"))
         (final neomacs-perf-scale--eglot-final-line-chars)
         (first (- neomacs-perf-scale--eglot-total-chars final 1))
         (snippet neomacs-perf-scale--eglot-snippet))
    (with-current-buffer buffer
      (let ((text (neomacs-perf-scale--repeat
                   snippet (1+ (/ (max first final) (length snippet))))))
        (insert (substring text 0 first) "\n" (substring text 0 final)))
      (neomacs-perf-scale--check
       (= (buffer-size) neomacs-perf-scale--eglot-total-chars)
       "eglot buffer has %d characters" (buffer-size)))
    (let ((final-bol (+ first 2)))
      (list :buffer buffer :final-bol final-bol
            :final-length final))))

(defun neomacs-perf-scale--eglot-range (state back length)
  (let ((start (- (plist-get state :final-length) back)))
    (list :start (list :line 1 :character start)
          :end (list :line 1 :character (+ start length)))))

(defun neomacs-perf-scale--eglot-document-symbols (state)
  (cl-labels ((symbol (spec)
                (pcase-let ((`(,name ,kind ,back ,length ,children) spec))
                  (let ((range (neomacs-perf-scale--eglot-range state back length)))
                    (list :name name :kind kind :range range
                          :selectionRange range
                          :children (vconcat (mapcar #'symbol children)))))))
    (vconcat (mapcar #'symbol neomacs-perf-scale--eglot-symbols))))

(defun neomacs-perf-scale--eglot-flat-ranges (state)
  (let (ranges)
    (dolist (spec neomacs-perf-scale--eglot-symbols)
      (push (neomacs-perf-scale--eglot-range state (nth 2 spec) (nth 3 spec)) ranges)
      (dolist (child (nth 4 spec))
        (push (neomacs-perf-scale--eglot-range state (nth 2 child) (nth 3 child))
              ranges)))
    (nreverse ranges)))

(defun neomacs-perf-scale--eglot-expected-region (state back length)
  (let ((beg (+ (plist-get state :final-bol)
                (- (plist-get state :final-length) back))))
    (cons beg (+ beg length))))

(defun neomacs-perf-scale--eglot-range-run (state)
  (with-current-buffer (plist-get state :buffer)
    (mapcar #'eglot-range-region (plist-get state :ranges))))

(defun neomacs-perf-scale--eglot-range-verify (state answers)
  (let (expected)
    (dolist (spec neomacs-perf-scale--eglot-symbols)
      (push (neomacs-perf-scale--eglot-expected-region state (nth 2 spec) (nth 3 spec))
            expected)
      (dolist (child (nth 4 spec))
        (push (neomacs-perf-scale--eglot-expected-region state (nth 2 child) (nth 3 child))
              expected)))
    (neomacs-perf-scale--check (equal answers (nreverse expected))
                               "eglot ranges %S" answers)))

(defun neomacs-perf-scale--eglot-imenu-run (state)
  (with-current-buffer (plist-get state :buffer)
    (eglot--imenu-DocumentSymbol (plist-get state :symbols))))

(defun neomacs-perf-scale--eglot-imenu-verify (state answers)
  (let ((expected
         (mapcar
          (lambda (spec)
            (if (nth 4 spec)
                (cons (car spec)
                      (mapcar (lambda (child)
                                (cons (car child)
                                      (car (neomacs-perf-scale--eglot-expected-region
                                            state (nth 2 child) (nth 3 child)))))
                              (nth 4 spec)))
              (cons (car spec)
                    (car (neomacs-perf-scale--eglot-expected-region
                          state (nth 2 spec) (nth 3 spec))))))
          neomacs-perf-scale--eglot-symbols)))
    (neomacs-perf-scale--check (equal answers expected)
                               "imenu index %S, expected %S" answers expected)
    ;; The class's own region is converted too; check it reached the name.
    ;; Eglot before Emacs 31 records it only as `breadcrumb-region'.
    (let* ((name (car (car answers)))
           (region (or (get-text-property 0 'imenu-region name)
                       (get-text-property 0 'breadcrumb-region name))))
      (neomacs-perf-scale--check
       (equal region (neomacs-perf-scale--eglot-expected-region state 9000 1800))
       "class region %S" region))))

;;;; Org notes

(defconst neomacs-perf-scale--org-paragraphs 180000)
(defconst neomacs-perf-scale--org-summary "Summary of the observations below.")

(defun neomacs-perf-scale--org-paragraph (i)
  (format "Entry %06d records a routine observation about the system.\n" i))

(defun neomacs-perf-scale--org-notes-prepare ()
  "180,000 one-line paragraphs separated by blank lines under a summary,
with no headings; one warm `org-element-at-point' at the first marker."
  (require 'org)
  (require 'org-element)
  (let* ((buffer (neomacs-perf-scale--fresh-buffer " *scale-org-notes*"))
         (n neomacs-perf-scale--org-paragraphs)
         (fractions '(63 84 72))
         (indices (mapcar (lambda (f) (/ (* f n) 100)) fractions))
         markers)
    (with-current-buffer buffer
      (insert neomacs-perf-scale--org-summary "\n\n")
      (let ((chunks nil))
        (dotimes (i n)
          (push (neomacs-perf-scale--org-paragraph i) chunks)
          (unless (= i (1- n)) (push "\n" chunks)))
        (insert (apply #'concat (nreverse chunks))))
      (org-mode)
      (dolist (index indices)
        (goto-char (point-min))
        (forward-line (+ 2 (* 2 index)))
        (neomacs-perf-scale--check
         (looking-at (regexp-quote (neomacs-perf-scale--org-paragraph index)))
         "marker for entry %d is misplaced" index)
        (push (copy-marker (point)) markers))
      (setq markers (nreverse markers))
      (goto-char (car markers))
      (org-element-at-point))
    (list :buffer buffer :markers markers :indices indices
          :summary-end (1+ (length neomacs-perf-scale--org-summary)))))

(defun neomacs-perf-scale--org-notes-run (state)
  "At each marker: append a note to the summary, then query the paragraph."
  (with-current-buffer (plist-get state :buffer)
    (let ((k 0) answers)
      (dolist (marker (plist-get state :markers))
        (goto-char (+ (plist-get state :summary-end) (* k 8)))
        (insert (format " Note %d." (1+ k)))
        (goto-char marker)
        (let ((element (org-element-at-point)))
          (push (list (org-element-type element)
                      (- (org-element-property :begin element) marker)
                      (- (org-element-property :end element) marker)
                      (- (org-element-property :contents-begin element) marker)
                      (- (org-element-property :contents-end element) marker)
                      (org-element-property :post-blank element))
                answers))
        (setq k (1+ k)))
      (nreverse answers))))

(defun neomacs-perf-scale--org-notes-reset (state)
  (with-current-buffer (plist-get state :buffer)
    (let ((start (plist-get state :summary-end)))
      (neomacs-perf-scale--check
       (equal (buffer-substring-no-properties start (+ start 24))
              " Note 1. Note 2. Note 3.")
       "summary notes are %S"
       (buffer-substring-no-properties start (+ start 24)))
      (delete-region start (+ start 24)))))

(defun neomacs-perf-scale--org-notes-verify (_state answers)
  (let ((len (length (neomacs-perf-scale--org-paragraph 0))))
    ;; Paragraph, starting at the marker, contents through its newline, one
    ;; trailing blank line.
    (neomacs-perf-scale--check
     (equal answers (make-list 3 (list 'paragraph 0 (1+ len) 0 len 1)))
     "org elements %S" answers)))

;;;; ORG-NEWS headings

(defvar org-outline-regexp-bol)

(defun neomacs-perf-scale--org-news-buffer (undo)
  (require 'org)
  (let ((buffer (generate-new-buffer " *scale-org-news*")))
    (with-current-buffer buffer
      (let ((coding-system-for-read 'utf-8))
        (insert-file-contents
         (neomacs-perf-scale--required-environment "NEOMACS_PERF_SCALE_ORG_NEWS")))
      (org-mode)
      (if undo (buffer-enable-undo) (buffer-disable-undo))
      (goto-char (point-min)))
    buffer))

(defun neomacs-perf-scale--org-news-edits-prepare ()
  "For Org 8.0.1, 7.9.2 and 7.8.11, find the Agenda section and a marker in
the body of its first subheading."
  (let ((buffer (neomacs-perf-scale--org-news-buffer t))
        entries comment-anchor)
    (with-current-buffer buffer
      (goto-char (point-min))
      (re-search-forward "^\\* Version ")
      ;; Insertion type t: the anchor advances past each comment, so the
      ;; three comments end up immediately before it, in insertion order.
      (setq comment-anchor (copy-marker (line-beginning-position) t))
      (dolist (version '("8.0.1" "7.9.2" "7.8.11"))
        (goto-char (point-min))
        (re-search-forward (concat "^\\* Version " (regexp-quote version) "$"))
        (let ((section-end (save-excursion
                             (if (re-search-forward "^\\* " nil t)
                                 (line-beginning-position)
                               (point-max)))))
          (re-search-forward "^\\*\\*\\*+ \\(?:Org \\)?Agenda$" section-end)
          (let ((heading (copy-marker (line-beginning-position)))
                child-end)
            (setq child-end (save-excursion
                              (forward-line 1)
                              (if (re-search-forward "^\\*\\{1,3\\} " section-end t)
                                  (line-beginning-position)
                                section-end)))
            (forward-line 1)
            (re-search-forward "^\\*\\*\\*\\*+ " child-end)
            (forward-line 1)
            (neomacs-perf-scale--check (not (org-at-heading-p))
                                       "Org %s Agenda marker is on a heading" version)
            (push (list version heading (copy-marker (point))) entries)))))
    (list :buffer buffer :anchor comment-anchor :entries (nreverse entries)
          :undo-list (buffer-local-value 'buffer-undo-list buffer))))

(defun neomacs-perf-scale--org-news-comment (k)
  (format "# Reviewed agenda change %d of three\n" (1+ k)))

(defun neomacs-perf-scale--org-news-edits-run (state)
  (with-current-buffer (plist-get state :buffer)
    (let ((k 0) answers)
      (dolist (entry (plist-get state :entries))
        (goto-char (plist-get state :anchor))
        (insert (neomacs-perf-scale--org-news-comment k))
        (goto-char (nth 2 entry))
        (org-up-heading-safe)
        (push (- (point) (nth 1 entry)) answers)
        (setq k (1+ k)))
      (nreverse answers))))

(defun neomacs-perf-scale--org-news-edits-reset (state)
  (with-current-buffer (plist-get state :buffer)
    (let* ((end (marker-position (plist-get state :anchor)))
           (text (mapconcat #'neomacs-perf-scale--org-news-comment '(0 1 2) ""))
           (start (- end (length text))))
      (neomacs-perf-scale--check
       (equal (buffer-substring-no-properties start end) text)
       "ORG-NEWS comments are %S" (buffer-substring-no-properties start end))
      (delete-region start end)
      ;; Drop the measured insertions' and this cleanup's undo records, so
      ;; every iteration edits against the same undo history.
      (setq buffer-undo-list (plist-get state :undo-list)))))

(defun neomacs-perf-scale--org-news-edits-verify (state answers)
  (neomacs-perf-scale--check (equal answers '(0 0 0))
                             "org-up-heading-safe offsets %S" answers)
  (with-current-buffer (plist-get state :buffer)
    (dolist (entry (plist-get state :entries))
      (save-excursion
        (goto-char (nth 1 entry))
        (neomacs-perf-scale--check (looking-at "\\*\\*\\*+ \\(?:Org \\)?Agenda$")
                                   "Org %s parent is not its Agenda heading"
                                   (car entry))))))

(defun neomacs-perf-scale--org-news-heading-level ()
  "Star count of the `org-outline-regexp-bol' match just made."
  (- (match-end 0) (match-beginning 0) 1))

(defun neomacs-perf-scale--org-news-expected-navigation (start)
  "Return (UP END) for START, derived from heading star counts alone.
UP is the parent of the heading containing START, or that heading when it
has no parent (`org-up-heading-safe').  END is the next heading at the same
or a higher level, or `point-max' (`org-end-of-subtree' with TO-HEADING)."
  (save-excursion
    (goto-char start)
    (end-of-line)
    (neomacs-perf-scale--check (re-search-backward org-outline-regexp-bol nil t)
                               "ORG-NEWS start %d precedes the first heading" start)
    (let* ((heading (point))
           (level (neomacs-perf-scale--org-news-heading-level))
           (up heading)
           (end (point-max)))
      (while (and (= up heading) (re-search-backward org-outline-regexp-bol nil t))
        (when (< (neomacs-perf-scale--org-news-heading-level) level)
          (setq up (point))))
      (goto-char heading)
      (end-of-line)
      (while (and (= end (point-max)) (re-search-forward org-outline-regexp-bol nil t))
        (when (<= (neomacs-perf-scale--org-news-heading-level) level)
          (setq end (match-beginning 0))))
      (list up end))))

(defun neomacs-perf-scale--org-news-navigation-prepare ()
  "200 line beginnings spread through ORG-NEWS, undo disabled, each with
its expected destinations."
  (let ((buffer (neomacs-perf-scale--org-news-buffer nil)) starts expected)
    (with-current-buffer buffer
      (let ((step (/ (point-max) 210)))
        (dotimes (i 200)
          (goto-char (+ 1000 (* i step)))
          (let ((start (line-beginning-position)))
            (push start starts)
            (push (neomacs-perf-scale--org-news-expected-navigation start)
                  expected)))))
    (list :buffer buffer :starts (nreverse starts)
          :expected (apply #'nconc (nreverse expected)))))

(defun neomacs-perf-scale--org-news-navigation-run (state)
  (with-current-buffer (plist-get state :buffer)
    (let (answers)
      (dolist (start (plist-get state :starts))
        (goto-char start)
        (org-up-heading-safe)
        (push (point) answers)
        (goto-char start)
        (org-end-of-subtree t t)
        (push (point) answers))
      (nreverse answers))))

;; Expected values come from star counts alone, so a navigation that left
;; point unchanged, or stopped at the wrong heading, fails here.
(defun neomacs-perf-scale--org-news-navigation-verify (state answers)
  (let ((rest answers) (expected (plist-get state :expected)))
    (neomacs-perf-scale--check (= (length answers) (length expected))
                               "%d navigation answers, expected %d"
                               (length answers) (length expected))
    (dolist (start (plist-get state :starts))
      (let ((up (pop rest)) (end (pop rest))
            (expected-up (pop expected)) (expected-end (pop expected)))
        (neomacs-perf-scale--check (= up expected-up)
                                   "up-heading from %d reached %d, expected %d"
                                   start up expected-up)
        (neomacs-perf-scale--check (= end expected-end)
                                   "end-of-subtree from %d reached %d, expected %d"
                                   start end expected-end)))))

;;;; JSON Lines

(defconst neomacs-perf-scale--json-record-limit (* 16 1024 1024))

(defun neomacs-perf-scale--json-event (i)
  (format "{\"ts\":\"2026-12-16T14:%02d:%02dZ\",\"method\":\"GET\",\"path\":\"/api/v1/items/%05d\",\"status\":%d,\"ms\":%d}"
          (% (/ i 60) 60) (% i 60) i (if (zerop (% i 37)) 500 200) (% (* i 7) 997)))

(defun neomacs-perf-scale--json-prepare ()
  "Four ASCII records just under 16 MiB, each repeating a cycle of 512 HTTP
events; bookmark the last 16 errors of each record."
  (let* ((buffer (neomacs-perf-scale--fresh-buffer " *scale-json*"))
         (cycle (mapconcat #'neomacs-perf-scale--json-event
                           (number-sequence 0 511) ","))
         bookmarks)
    (with-current-buffer buffer
      (dotimes (record 4)
        (let* ((head (format "{\"record\":%d,\"events\":[" record))
               (tail "]}\n")
               (count (/ (- neomacs-perf-scale--json-record-limit
                            (length head) (length tail))
                         (1+ (length cycle))))
               (bol (point)))
          (insert head)
          (insert (substring (neomacs-perf-scale--repeat (concat cycle ",") count)
                             0 -1))
          (insert tail)
          (save-excursion
            (let (found)
              (forward-line -1)
              (end-of-line)
              (dotimes (_ 16)
                (re-search-backward "\"status\":500" bol)
                (save-excursion
                  (search-backward "{\"ts\"" bol)
                  (push (cons (point) (- (point) bol)) found)))
              (setq bookmarks (append bookmarks found)))))))
    (list :buffer buffer :bookmarks bookmarks)))

(defun neomacs-perf-scale--json-run (state)
  (with-current-buffer (plist-get state :buffer)
    (let (answers)
      (dolist (bookmark (plist-get state :bookmarks))
        (goto-char (car bookmark))
        (push (cons (point) (current-column)) answers))
      (nreverse answers))))

(defun neomacs-perf-scale--json-verify (state answers)
  (neomacs-perf-scale--check (equal answers (plist-get state :bookmarks))
                             "JSON Lines positions/columns %S, expected %S"
                             (seq-take answers 2)
                             (seq-take (plist-get state :bookmarks) 2)))

;;;; Dired

(defconst neomacs-perf-scale--dired-files 5000)

(defun neomacs-perf-scale--dired-prepare ()
  (require 'dired)
  (let ((directory (file-name-as-directory
                    (make-temp-file "neomacs-perf-dired-" t))))
    (condition-case error-data
        (dotimes (i neomacs-perf-scale--dired-files)
          (write-region "x\n" nil (expand-file-name (format "f%05d" i) directory)
                        nil 'silent))
      ;; The driver only cleans up state that prepare returned.
      (error (delete-directory directory t)
             (signal (car error-data) (cdr error-data))))
    (list :directory directory :listings nil)))

(defun neomacs-perf-scale--dired-run (state)
  (let ((buffer (dired-noselect (plist-get state :directory))))
    (plist-put state :last-buffer buffer)
    (list (with-current-buffer buffer
            (count-lines (point-min) (point-max))))))

(defun neomacs-perf-scale--dired-reset (state)
  (let ((buffer (plist-get state :last-buffer)))
    (with-current-buffer buffer
      (let ((files 0))
        (goto-char (point-min))
        (while (re-search-forward " f[0-9]\\{5\\}$" nil t)
          (setq files (1+ files)))
        (neomacs-perf-scale--check (= files neomacs-perf-scale--dired-files)
                                   "dired listed %d files" files)))
    (kill-buffer buffer)))

(defun neomacs-perf-scale--dired-verify (_state answers)
  (neomacs-perf-scale--check (> (car answers) neomacs-perf-scale--dired-files)
                             "dired buffer has only %d lines" (car answers)))

(defun neomacs-perf-scale--dired-cleanup (state)
  (delete-directory (plist-get state :directory) t))

;;;; Scenario table

(defun neomacs-perf-scale--scenario (name)
  "Return (PREPARE RUN VERIFY RESET CLEANUP) for scenario NAME."
  (pcase name
    ("scale-fold-motion"
     (list (lambda () (neomacs-perf-scale--fold-prepare t))
           (lambda (s) (neomacs-perf-scale--fold-run s 'down))
           (lambda (s a) (neomacs-perf-scale--fold-verify s 'down a))
           nil nil))
    ("scale-fold-motion-plain"
     (list (lambda () (neomacs-perf-scale--fold-prepare nil))
           (lambda (s) (neomacs-perf-scale--fold-run s 'down))
           (lambda (s a) (neomacs-perf-scale--fold-verify s 'down a))
           nil nil))
    ("scale-fold-motion-backward"
     (list (lambda () (neomacs-perf-scale--fold-prepare t))
           (lambda (s) (neomacs-perf-scale--fold-run s 'up))
           (lambda (s a) (neomacs-perf-scale--fold-verify s 'up a))
           nil nil))
    ("scale-overlay-buttons"
     (list (lambda () (neomacs-perf-scale--buttons-prepare 100000 'face))
           #'neomacs-perf-scale--buttons-run
           #'neomacs-perf-scale--buttons-verify nil nil))
    ("scale-overlay-buttons-category"
     (list (lambda () (neomacs-perf-scale--buttons-prepare 10000 'category))
           #'neomacs-perf-scale--buttons-run
           #'neomacs-perf-scale--buttons-verify nil nil))
    ("scale-overlay-property-change"
     (list #'neomacs-perf-scale--property-change-prepare
           #'neomacs-perf-scale--property-change-run
           #'neomacs-perf-scale--property-change-verify nil nil))
    ("scale-overlay-property-change-face"
     (list #'neomacs-perf-scale--property-change-prepare
           #'neomacs-perf-scale--property-change-face-run
           #'neomacs-perf-scale--property-change-verify nil nil))
    ("scale-eglot-range-region"
     (list (lambda ()
             (let ((s (neomacs-perf-scale--eglot-prepare)))
               (plist-put s :ranges (neomacs-perf-scale--eglot-flat-ranges s))))
           #'neomacs-perf-scale--eglot-range-run
           #'neomacs-perf-scale--eglot-range-verify nil nil))
    ("scale-eglot-imenu"
     (list (lambda ()
             (let ((s (neomacs-perf-scale--eglot-prepare)))
               (plist-put s :symbols (neomacs-perf-scale--eglot-document-symbols s))))
           #'neomacs-perf-scale--eglot-imenu-run
           #'neomacs-perf-scale--eglot-imenu-verify nil nil))
    ("scale-org-element-notes"
     (list #'neomacs-perf-scale--org-notes-prepare
           #'neomacs-perf-scale--org-notes-run
           #'neomacs-perf-scale--org-notes-verify
           #'neomacs-perf-scale--org-notes-reset nil))
    ("scale-org-news-up-heading"
     (list #'neomacs-perf-scale--org-news-edits-prepare
           #'neomacs-perf-scale--org-news-edits-run
           #'neomacs-perf-scale--org-news-edits-verify
           #'neomacs-perf-scale--org-news-edits-reset nil))
    ("scale-org-news-navigation"
     (list #'neomacs-perf-scale--org-news-navigation-prepare
           #'neomacs-perf-scale--org-news-navigation-run
           #'neomacs-perf-scale--org-news-navigation-verify nil nil))
    ("scale-json-lines"
     (list #'neomacs-perf-scale--json-prepare
           #'neomacs-perf-scale--json-run
           #'neomacs-perf-scale--json-verify nil nil))
    ("scale-dired"
     (list #'neomacs-perf-scale--dired-prepare
           #'neomacs-perf-scale--dired-run
           #'neomacs-perf-scale--dired-verify
           #'neomacs-perf-scale--dired-reset
           #'neomacs-perf-scale--dired-cleanup))
    (_ (error "unknown scale-stress workload %S" name))))

(defun neomacs-perf-scale--answer-count (answers)
  "Count answers; an Imenu index counts every symbol, nested or not."
  (let ((count 0))
    (dolist (answer answers)
      (setq count (+ count (if (and (consp answer) (consp (cdr answer))
                                    (stringp (car answer))
                                    (consp (cadr answer)))
                               (1+ (length (cdr answer)))
                             1))))
    count))

;;;; Driver

(defun neomacs-perf-scale--canonical (answer)
  "Copy ANSWER with text properties stripped from every string.
Editors attach different metadata to equal answers (Eglot 30 records
`breadcrumb-*' properties on Imenu names, Eglot 31 also `imenu-*'), so the
cross-editor digest hashes this copy; verifiers still see the raw answer."
  (cond ((stringp answer) (substring-no-properties answer))
        ((consp answer) (cons (neomacs-perf-scale--canonical (car answer))
                              (neomacs-perf-scale--canonical (cdr answer))))
        ((vectorp answer) (vconcat (mapcar #'neomacs-perf-scale--canonical answer)))
        (t answer)))

(defun neomacs-perf-scale--run ()
  (let* ((scenario (neomacs-perf-scale--required-environment "NEOMACS_PERF_WORKLOAD"))
         (result-path (neomacs-perf-scale--required-environment "NEOMACS_PERF_RESULT"))
         (sentinel-path (neomacs-perf-scale--required-environment "SENTINEL"))
         (iterations (string-to-number
                      (neomacs-perf-scale--required-environment "NEOMACS_PERF_ITERATIONS")))
         (status "error") (error-message nil) (exit-code 2)
         (elapsed-us 0) (wall-us 0) (completed 0)
         (answer-count 0) (answer-sha256 "")
         (gc-start-count 0) (gc-end-count 0) (gc-start-us 0) (gc-end-us 0)
         (state nil) (cleanup nil))
    (condition-case error-data
        (pcase-let ((`(,prepare ,run ,verify ,reset ,cleanup-fn)
                     (neomacs-perf-scale--scenario scenario)))
          (setq cleanup cleanup-fn)
          (unless (> iterations 0)
            (error "iterations must be positive"))
          (setq state (funcall prepare))
          (garbage-collect)
          (let ((runs nil))
            (setq gc-start-count gcs-done
                  gc-end-count gc-start-count
                  gc-start-us (round (* 1000000 gc-elapsed))
                  gc-end-us gc-start-us)
            (unwind-protect
                (progn
                  (neomacs-perf-scale--sampling-command "enable")
                  (dotimes (_ iterations)
                    (let ((cpu-start (neomacs-perf-scale--cpu-us))
                          (wall-start (float-time))
                          answers)
                      (setq answers (funcall run state))
                      (setq elapsed-us (+ elapsed-us
                                          (- (neomacs-perf-scale--cpu-us) cpu-start))
                            wall-us (+ wall-us
                                       (round (* 1000000 (- (float-time) wall-start)))))
                      (push answers runs)
                      (setq completed (1+ completed))
                      ;; Untimed: restore the input for the next iteration.
                      (when reset (funcall reset state)))))
              (unwind-protect
                  (neomacs-perf-scale--sampling-command "disable")
                (setq gc-end-count gcs-done
                      gc-end-us (round (* 1000000 gc-elapsed)))))
            (setq runs (nreverse runs))
            (dolist (answers runs)
              (funcall verify state answers))
            (neomacs-perf-scale--check
             (cl-every (lambda (answers) (equal answers (car runs))) runs)
             "iterations returned different answers")
            (setq answer-count (neomacs-perf-scale--answer-count (car runs))
                  answer-sha256 (secure-hash 'sha256
                                             (prin1-to-string
                                              (neomacs-perf-scale--canonical (car runs))))))
          (setq status "ok" exit-code 0))
      (error
       (setq error-message (error-message-string error-data))
       (message "%s failed: %s" scenario error-message)))
    (when (and cleanup state)
      (ignore-errors (funcall cleanup state)))
    (neomacs-perf-scale--close-gate)
    (with-temp-file result-path
      (insert (json-serialize
               `((schema_version . 1)
                 (scenario . ,scenario)
                 (status . ,status)
                 (iterations . ,completed)
                 (elapsed_us . ,elapsed-us)
                 (elapsed_wall_us . ,wall-us)
                 (gcs_done_start . ,gc-start-count)
                 (gcs_done_end . ,gc-end-count)
                 (gcs_done_delta . ,(- gc-end-count gc-start-count))
                 (gc_elapsed_us_start . ,gc-start-us)
                 (gc_elapsed_us_end . ,gc-end-us)
                 (gc_elapsed_us_delta . ,(- gc-end-us gc-start-us))
                 (answer_count . ,answer-count)
                 (answer_sha256 . ,answer-sha256)
                 (error . ,error-message))
               :false-object :json-false :null-object nil)))
    (write-region "done\n" nil sentinel-path nil 'silent)
    (kill-emacs exit-code)))

(if noninteractive
    (neomacs-perf-scale--run)
  (run-at-time 0 nil #'neomacs-perf-scale--run))

;;; scale-stress.el ends here
