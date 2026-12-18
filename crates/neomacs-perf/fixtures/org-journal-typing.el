;;; org-journal-typing.el --- GUI held-key typing over an overlay-rich org journal -*- lexical-binding: t; -*-

;; Review-only diagnostic workload for overlay/property-query typing
;; latency: open a synthetic yearly org-journal with today's entry, enable
;; per-line git-gutter overlays (unchanged-sign is non-nil), org-superstar,
;; org-indent, display-line-numbers, visual-line, tab-line, tab-bar and
;; font-lock, settle the GUI display, then type `i' repeatedly with a forced
;; redisplay after every key and restore the original buffer.

(require 'cl-lib)
(require 'json)

(defvar neomacs-perf-typing--gate-process nil)
(defvar neomacs-perf-typing--gate-response "")

(defun neomacs-perf-typing--required-environment (name)
  (or (getenv name)
      (error "required performance environment variable %s is absent" name)))

(defun neomacs-perf-typing--gate-filter (_process output)
  (setq neomacs-perf-typing--gate-response
        (concat neomacs-perf-typing--gate-response output)))

(defun neomacs-perf-typing--sampling-command (command)
  (let ((port-text (getenv "NEOMACS_PERF_GATE_PORT")))
    (when port-text
      (unless (process-live-p neomacs-perf-typing--gate-process)
        (setq neomacs-perf-typing--gate-process
              (make-network-process
               :name "neomacs-perf-typing-gate"
               :family 'ipv4 :host "127.0.0.1"
               :service (string-to-number port-text)
               :coding 'binary :noquery t
               :filter #'neomacs-perf-typing--gate-filter)))
      (setq neomacs-perf-typing--gate-response "")
      (process-send-string neomacs-perf-typing--gate-process
                           (concat command "\n"))
      (let ((deadline (+ (float-time) 30.0)))
        (while (and (not (string-suffix-p "\n" neomacs-perf-typing--gate-response))
                    (< (float-time) deadline))
          (unless (process-live-p neomacs-perf-typing--gate-process)
            (error "performance gate disconnected during %s" command))
          (accept-process-output neomacs-perf-typing--gate-process 0.05)))
      (unless (equal neomacs-perf-typing--gate-response "ack\n")
        (error "performance gate rejected %s: %S"
               command neomacs-perf-typing--gate-response)))))

(defun neomacs-perf-typing--cpu-us ()
  (let ((cpu (current-cpu-time)))
    (round (* (car cpu) (/ 1000000.0 (cdr cpu))))))

(defun neomacs-perf-typing--time (function)
  (let ((started (neomacs-perf-typing--cpu-us)))
    (funcall function)
    (max 1 (- (neomacs-perf-typing--cpu-us) started))))

(defun neomacs-perf-typing--overlay-count ()
  (length (overlays-in (point-min) (point-max))))

(defun neomacs-perf-typing--git-gutter-overlay-count ()
  (let ((count 0))
    (dolist (overlay (overlays-in (point-min) (point-max)))
      (when (overlay-get overlay 'git-gutter)
        (setq count (1+ count))))
    count))

(defun neomacs-perf-typing--buffer-checksum ()
  (secure-hash 'sha256
               (buffer-substring-no-properties (point-min) (point-max))))

(defun neomacs-perf-typing--org-mode-setup ()
  (when (fboundp 'org-superstar-mode) (org-superstar-mode 1))
  (when (fboundp 'org-indent-mode) (org-indent-mode 1))
  (when (fboundp 'display-line-numbers-mode) (display-line-numbers-mode 1))
  (when (fboundp 'visual-line-mode) (visual-line-mode 1))
  (when (fboundp 'tab-line-mode) (tab-line-mode 1))
  (when (fboundp 'font-lock-mode) (font-lock-mode 1)))

(defun neomacs-perf-typing--configure ()
  (set-time-zone-rule "UTC0")
  (require 'org)
  (require 'org-journal)
  (require 'org-superstar)
  (require 'org-indent)
  (require 'display-line-numbers)
  (require 'git-gutter)
  (setq org-journal-dir
        (neomacs-perf-typing--required-environment "NEOMACS_PERF_JOURNAL_DIR")
        org-journal-date-format "%F, %A"
        org-journal-time-format "%T "
        org-journal-file-format "%Y.org"
        org-journal-file-type 'yearly
        org-journal-enable-agenda-integration nil
        org-journal-enable-cache t
        org-journal-carryover-items ""
        org-journal-prefix-key nil
        org-journal-find-file-fn 'find-file
        org-superstar-leading-bullet ?\s
        git-gutter:unchanged-sign ""
        git-gutter:update-interval 0
        git-gutter:hide-gutter nil
        font-lock-maximum-decoration t)
  (add-hook 'org-mode-hook #'neomacs-perf-typing--org-mode-setup)
  (require 'tab-bar nil t)
  (when (fboundp 'tab-line-mode) (require 'tab-line nil t))
  (when (fboundp 'tab-line-mode) (tab-line-mode 1))
  (when (fboundp 'global-tab-line-mode) (global-tab-line-mode 1))
  (when (fboundp 'tab-bar-mode) (tab-bar-mode 1))
  (global-git-gutter-mode 1))

(defun neomacs-perf-typing--journal-date ()
  (or (getenv "NEOMACS_PERF_JOURNAL_DATE")
      (format-time-string "%Y-%m-%d" nil t)))

(defun neomacs-perf-typing--entry-time ()
  (date-to-time (concat (neomacs-perf-typing--journal-date) " 12:00:00")))

(defun neomacs-perf-typing--wait-for-gutter ()
  "Wait until git-gutter has populated one overlay per journal line."
  (let* ((lines (max 1 (count-lines (point-min) (point-max))))
         (target lines)
         (deadline (+ (float-time) 60.0))
         (stable 0)
         (last -1)
         (count 0))
    (while (and (< (float-time) deadline) (< stable 3))
      (accept-process-output nil 0.05)
      (setq count (neomacs-perf-typing--git-gutter-overlay-count))
      (if (and (>= count target) (= count last))
          (setq stable (1+ stable))
        (setq stable 0))
      (setq last count))
    (when (or (< count target) (< stable 3))
      (let* ((file (and (buffer-file-name) (file-name-nondirectory (buffer-file-name))))
             (proc-buf (and file (get-buffer (concat " *git-gutter-" file "-*")))))
        (error "git-gutter produced %d overlays (target %d, stable %d) for %d journal lines (mode=%S enabled=%S diffinfos=%S display-p=%S view-fn=%S file=%S git=%S in-repo=%S vcs=%S proc=%S)"
               count target stable lines git-gutter-mode git-gutter:enabled
               (length (and (boundp 'git-gutter:diffinfos) git-gutter:diffinfos))
               git-gutter:display-p git-gutter:view-diff-function
               (buffer-file-name) (executable-find "git" t)
               (condition-case err (git-gutter:in-repository-p) (error err))
               (and (boundp 'git-gutter:vcs-type) git-gutter:vcs-type)
               (if proc-buf
                   (with-current-buffer proc-buf (buffer-string))
                 "<no process buffer>"))))
    count))

(defun neomacs-perf-typing--mode-boolean (mode)
  (and (boundp mode) (not (null (symbol-value mode)))))

(defun neomacs-perf-typing--write-result
    (path status iterations elapsed-us elapsed-wall-us operation-count
          open-us fontify-us settle-us typing-us
          expected-mode actual-mode
          org-superstar-active git-gutter-active org-indent-active
          display-line-numbers-active visual-line-active font-lock-active
          tab-line-active tab-bar-active
          overlay-count-min overlay-count-final
          git-gutter-overlay-count-min
          stable-checksum entry-created journal-line-count
          initial-buffer-size final-buffer-size restored-size
          buffer-restored buffer-multibyte latency-samples error-message)
  (with-temp-file path
    (insert
     (json-serialize
      `((schema_version . 1)
        (scenario . "org-journal-typing")
        (status . ,status)
        (iterations . ,iterations)
        (elapsed_us . ,elapsed-us)
        (elapsed_wall_us . ,elapsed-wall-us)
        (operation_count . ,operation-count)
        (open_phase_us . ,open-us)
        (fontify_phase_us . ,fontify-us)
        (settle_phase_us . ,settle-us)
        (typing_phase_us . ,typing-us)
        (expected_major_mode . ,expected-mode)
        (actual_major_mode . ,actual-mode)
        (org_superstar_active . ,(if org-superstar-active t :json-false))
        (git_gutter_active . ,(if git-gutter-active t :json-false))
        (org_indent_active . ,(if org-indent-active t :json-false))
        (display_line_numbers_active
         . ,(if display-line-numbers-active t :json-false))
        (visual_line_active . ,(if visual-line-active t :json-false))
        (font_lock_active . ,(if font-lock-active t :json-false))
        (tab_line_active . ,(if tab-line-active t :json-false))
        (tab_bar_active . ,(if tab-bar-active t :json-false))
        (overlay_count_min . ,overlay-count-min)
        (overlay_count_final . ,overlay-count-final)
        (git_gutter_overlay_count_min . ,git-gutter-overlay-count-min)
        (stable_checksum . ,(if stable-checksum t :json-false))
        (entry_created . ,(if entry-created t :json-false))
        (journal_line_count . ,journal-line-count)
        (initial_buffer_size . ,initial-buffer-size)
        (final_buffer_size . ,final-buffer-size)
        (restored_size . ,restored-size)
        (buffer_restored . ,(if buffer-restored t :json-false))
        (buffer_multibyte . ,(if buffer-multibyte t :json-false))
        (key_latency_samples_us . ,(vconcat latency-samples))
        (error . ,error-message))
      :false-object :json-false :null-object nil))))

(defun neomacs-perf-typing--today-heading-present-p ()
  (save-excursion
    (goto-char (point-min))
    (search-forward
     (format-time-string org-journal-date-format
                         (neomacs-perf-typing--entry-time))
     nil t)))

(defun neomacs-perf-typing--run ()
  (let* ((iterations (string-to-number
                      (neomacs-perf-typing--required-environment
                       "NEOMACS_PERF_ITERATIONS")))
         (result-path (neomacs-perf-typing--required-environment
                       "NEOMACS_PERF_RESULT"))
         (sentinel-path (neomacs-perf-typing--required-environment "SENTINEL"))
         (status "error")
         (error-message nil)
         (exit-code 2)
         (elapsed-us 0)
         (elapsed-wall-us 0)
         (operation-count 0)
         (open-us 0) (fontify-us 0) (settle-us 0) (typing-us 0)
         (expected-mode "org-journal-mode")
         (actual-mode "")
         (org-superstar-active nil) (git-gutter-active nil)
         (org-indent-active nil) (display-line-numbers-active nil)
         (visual-line-active nil) (font-lock-active nil)
         (tab-line-active nil) (tab-bar-active nil)
         (overlay-count-min most-positive-fixnum)
         (overlay-count-final 0)
         (git-gutter-overlay-count-min most-positive-fixnum)
         (stable-checksum nil)
         (entry-created nil)
         (journal-line-count 0)
         (initial-buffer-size 0)
         (final-buffer-size 0)
         (restored-size 0)
         (buffer-restored nil)
         (buffer-multibyte nil)
         (latency-samples nil))
    (condition-case error-data
        (progn
          (neomacs-perf-typing--configure)
          (let* ((journal-date (neomacs-perf-typing--journal-date))
                 (journal-year (substring journal-date 0 4))
                 (entry-time (neomacs-perf-typing--entry-time))
                 (journal-file (expand-file-name
                                (concat journal-year ".org")
                                org-journal-dir))
                 (entry-existed
                  (and (file-exists-p journal-file)
                       (with-temp-buffer
                         (insert-file-contents journal-file)
                         (neomacs-perf-typing--today-heading-present-p)))))
            (garbage-collect)
            (setq open-us
                  (neomacs-perf-typing--time
                   (lambda () (org-journal-new-entry nil entry-time))))
            (let ((buffer (current-buffer)))
              (with-current-buffer buffer
                (let ((window (frame-selected-window)))
                  (when (and window
                             (not (eq (window-buffer window) buffer)))
                    (switch-to-buffer buffer)))
                (setq entry-created
                      (and (not entry-existed)
                           (neomacs-perf-typing--today-heading-present-p)))
                (setq fontify-us
                      (neomacs-perf-typing--time
                       (lambda ()
                         (font-lock-ensure (point-min) (point-max)))))
                ;; Persist today's new entry so git-gutter sees a real
                ;; working-tree diff; unchanged-sign then puts a sign on
                ;; every unchanged line as well.
                (save-buffer)
                (when (fboundp 'git-gutter-mode)
                  (let ((stale
                         (and (fboundp 'git-gutter:diff-process-buffer)
                              (git-gutter:base-file)
                              (get-buffer
                               (git-gutter:diff-process-buffer
                                (git-gutter:base-file))))))
                    (when stale
                      (let ((proc (get-buffer-process stale)))
                        (when proc (delete-process proc)))
                      (kill-buffer stale)))
                  (git-gutter-mode 1))
                (when (fboundp 'git-gutter)
                  (git-gutter))
                (redisplay t)
                (setq settle-us
                      (neomacs-perf-typing--time
                       #'neomacs-perf-typing--wait-for-gutter))
                (redisplay t)
                (setq expected-mode "org-journal-mode"
                      actual-mode (symbol-name major-mode)
                      org-superstar-active
                      (neomacs-perf-typing--mode-boolean 'org-superstar-mode)
                      git-gutter-active
                      (neomacs-perf-typing--mode-boolean 'git-gutter-mode)
                      org-indent-active
                      (neomacs-perf-typing--mode-boolean 'org-indent-mode)
                      display-line-numbers-active
                      (neomacs-perf-typing--mode-boolean
                       'display-line-numbers-mode)
                      visual-line-active
                      (neomacs-perf-typing--mode-boolean 'visual-line-mode)
                      font-lock-active
                      (neomacs-perf-typing--mode-boolean 'font-lock-mode)
                      tab-line-active
                      (or (neomacs-perf-typing--mode-boolean 'tab-line-mode)
                          (neomacs-perf-typing--mode-boolean
                           'global-tab-line-mode))
                      tab-bar-active
                      (neomacs-perf-typing--mode-boolean 'tab-bar-mode)
                      journal-line-count
                      (max 1 (count-lines (point-min) (point-max)))
                      overlay-count-min (neomacs-perf-typing--overlay-count)
                      overlay-count-final overlay-count-min
                      git-gutter-overlay-count-min
                      (neomacs-perf-typing--git-gutter-overlay-count)
                      initial-buffer-size (buffer-size)
                      buffer-multibyte
                      (and (boundp 'enable-multibyte-characters)
                           enable-multibyte-characters))
                (let ((initial-checksum (neomacs-perf-typing--buffer-checksum)))
                  (goto-char (point-max))
                  (redisplay t)
                  (neomacs-perf-typing--sampling-command "enable")
                  (unwind-protect
                      (dotimes (_ iterations)
                        (let ((key-wall (float-time))
                              (key-cpu (neomacs-perf-typing--cpu-us)))
                          (let ((last-command-event ?i))
                            (call-interactively #'self-insert-command))
                          (redisplay t)
                          (let ((latency (max 1 (round (* 1000000
                                                        (- (float-time) key-wall)))))
                                (cpu (- (neomacs-perf-typing--cpu-us) key-cpu)))
                            (push latency latency-samples)
                            (setq elapsed-wall-us (+ elapsed-wall-us latency)
                                  elapsed-us (+ elapsed-us (max 1 cpu)))))
                        (setq overlay-count-min
                              (min overlay-count-min
                                   (neomacs-perf-typing--overlay-count))
                              git-gutter-overlay-count-min
                              (min git-gutter-overlay-count-min
                                   (neomacs-perf-typing--git-gutter-overlay-count))))
                    (neomacs-perf-typing--sampling-command "disable"))
                  (setq latency-samples (nreverse latency-samples)
                        elapsed-us (max 1 elapsed-us)
                        elapsed-wall-us (max 1 elapsed-wall-us)
                        operation-count (length latency-samples))
                  (setq final-buffer-size (buffer-size)
                        overlay-count-min
                        (min overlay-count-min
                             (neomacs-perf-typing--overlay-count))
                        git-gutter-overlay-count-min
                        (min git-gutter-overlay-count-min
                             (neomacs-perf-typing--git-gutter-overlay-count)))
                  ;; Undo the timed insertions and verify exact restoration.
                  (when (= final-buffer-size (+ initial-buffer-size iterations))
                    (goto-char (point-max))
                    (delete-char (- iterations))
                    (goto-char (point-max))
                    (redisplay t))
                  (goto-char (point-max))
                  (redisplay t)
                  (setq restored-size (buffer-size)
                        buffer-restored
                        (and (= restored-size initial-buffer-size)
                             (equal initial-checksum
                                    (neomacs-perf-typing--buffer-checksum)))
                        stable-checksum buffer-restored
                        overlay-count-min
                        (min overlay-count-min
                             (neomacs-perf-typing--overlay-count))
                        overlay-count-final
                        (neomacs-perf-typing--overlay-count)
                        git-gutter-overlay-count-min
                        (min git-gutter-overlay-count-min
                             (neomacs-perf-typing--git-gutter-overlay-count))
                        typing-us elapsed-us)));
              (setq status "ok" exit-code 0))))
      (error
       (setq error-message (error-message-string error-data))
       (message "org-journal-typing failed: %s" error-message)))
    (when (= overlay-count-min most-positive-fixnum)
      (setq overlay-count-min 0))
    (when (= git-gutter-overlay-count-min most-positive-fixnum)
      (setq git-gutter-overlay-count-min 0))
    (when (processp neomacs-perf-typing--gate-process)
      (delete-process neomacs-perf-typing--gate-process))
    (neomacs-perf-typing--write-result
     result-path status iterations elapsed-us elapsed-wall-us operation-count
     open-us fontify-us settle-us typing-us
     expected-mode actual-mode
     org-superstar-active git-gutter-active org-indent-active
     display-line-numbers-active visual-line-active font-lock-active
     tab-line-active tab-bar-active
     overlay-count-min overlay-count-final git-gutter-overlay-count-min
     stable-checksum entry-created journal-line-count
     initial-buffer-size final-buffer-size restored-size buffer-restored
     buffer-multibyte latency-samples error-message)
    (write-region "done\n" nil sentinel-path nil 'silent)
    (kill-emacs exit-code)))

(if noninteractive
    (neomacs-perf-typing--run)
  (run-at-time 0 nil #'neomacs-perf-typing--run))

;;; org-journal-typing.el ends here
