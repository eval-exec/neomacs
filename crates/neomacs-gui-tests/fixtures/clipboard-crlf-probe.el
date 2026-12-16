;;; clipboard-crlf-probe.el --- #951 CRLF kill-ring and foreign EOL parity probe -*- lexical-binding: t -*-

;; Supports three modes selected by `NEOMACS_CLIPBOARD_PROBE_MODE':
;;
;; 1. `kill-ring' (default):
;;    - Optionally reads an externally seeded CLIPBOARD selection before any kill.
;;    - Opens a mixed-EOL file (CRLF line 1, LF line 2, CRLF line 3).
;;    - Kills line 1 with `kill-ring-save' (M-w), marks `(car kill-ring)' with
;;      `yank-handler' = `(insert)', moves to char 12, and runs `yank' (C-y).
;;    - Records buffer codepoints, `(car kill-ring)' codepoints, whether
;;      `yank-handler' survived, and `(gui-selection-value)' AFTER the yank.
;;    - Optionally holds the published CLIPBOARD selection alive while an
;;      external X11/Wayland reader fetches it.
;;    - Round-trips own `"A\rB\n\rC\r\n\r\nD"` and own `"a\r\nb\r\n"` via
;;      `gui-set-selection' + `gui-get-selection' (both verbatim).
;;
;; 2. `foreign-eol':
;;    - Reads an externally seeded CLIPBOARD selection with:
;;      * `(gui-get-selection 'CLIPBOARD 'UTF8_STRING)'
;;      * `(gui-selection-value)'
;;      * `inhibit-eol-conversion' = t
;;      * `selection-coding-system' = 'utf-8-unix
;;    - Then sets our OWN `"a\r\nb\r\n"` and verifies `(gui-get-selection
;;      'CLIPBOARD 'UTF8_STRING)' stays verbatim `(97 13 10 98 13 10)'.
;;
;; 3. `weston-two-reads':
;;    - Waits for keyboard focus, then reads CLIPBOARD immediately (no
;;      settle delay) after signaling NEOMACS_CLIPBOARD_PUBLISH_READY, waits
;;      for NEOMACS_CLIPBOARD_PUBLISH_DONE, and reads again after the owner
;;      replaced the selection. Exercises the nested-Weston focused-offer
;;      row.

(defun neomacs-clipboard-crlf-probe--wait-for-file (path timeout-secs)
  "Wait for PATH, or signal when it never appears within TIMEOUT-SECS."
  (let ((deadline (+ (float-time) timeout-secs)))
    (while (and (not (file-exists-p path))
                (< (float-time) deadline))
      (sit-for 0.05))
    (unless (file-exists-p path)
      (error "Timed out after %ss waiting for %s" timeout-secs path))))

(defun neomacs-clipboard-crlf-probe--wait-for-focus-loss (timeout-secs)
  "Wait until the frame is not keyboard-focused, or signal on timeout."
  (let ((deadline (+ (float-time) timeout-secs)))
    (while (and (eq (frame-focus-state) t)
                (< (float-time) deadline))
      (sit-for 0.05))
    (when (eq (frame-focus-state) t)
      (error "Frame did not lose keyboard focus within %ss" timeout-secs))))

(defun neomacs-clipboard-crlf-probe--wait-for-focus (timeout-secs)
  (let ((deadline (+ (float-time) timeout-secs)))
    (while (and (not (eq (frame-focus-state) t))
                (< (float-time) deadline))
      (sit-for 0.05))
    (unless (eq (frame-focus-state) t)
      (error "Frame did not acquire keyboard focus: %S" (frame-focus-state)))))

(defun neomacs-clipboard-crlf-probe--run-weston-two-reads (lines)
  (let ((read1-done (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_READY")
                        (error "NEOMACS_CLIPBOARD_PUBLISH_READY is unset")))
        (read2-go (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_DONE")
                      (error "NEOMACS_CLIPBOARD_PUBLISH_DONE is unset"))))
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    ;; No settle delay: Winit dispatches the selection offer before it answers
    ;; the clipboard snapshot, so a read right after focus must already see
    ;; the selection Weston sent alongside wl_keyboard::enter.
    (let ((first (let ((inhibit-eol-conversion t))
                   (gui-get-selection 'CLIPBOARD 'UTF8_STRING))))
      (push (format "CLIPBOARD-951 WESTON-READ-1 %S"
                    (if (stringp first) (append first nil) first))
            lines))
    (with-temp-file read1-done
      (insert "done\n"))
    (neomacs-clipboard-crlf-probe--wait-for-file read2-go 25.0)
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    ;; The replacement owner published its selection before signaling
    ;; `read2-go`; the read below is the "selection set right before a read"
    ;; case and must not rely on a sleep.
    (let ((second (let ((inhibit-eol-conversion t))
                    (gui-get-selection 'CLIPBOARD 'UTF8_STRING))))
      (push (format "CLIPBOARD-951 WESTON-READ-2 %S"
                    (if (stringp second) (append second nil) second))
            lines))
    lines))

(defun neomacs-clipboard-crlf-probe--run-own-then-foreign (lines selection tag)
  "Store SELECTION from Neomacs, let an external owner replace it, and read.
TAG names the two records.  The external owner starts after Neomacs writes
NEOMACS_CLIPBOARD_PUBLISH_READY and signals NEOMACS_CLIPBOARD_PUBLISH_DONE
after it has published its own selection."
  (let ((ready (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_READY")
                   (error "NEOMACS_CLIPBOARD_PUBLISH_READY is unset")))
        (go (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_DONE")
                (error "NEOMACS_CLIPBOARD_PUBLISH_DONE is unset"))))
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    (gui-set-selection selection "neomacs-own-kill")
    (let ((own (gui-get-selection selection 'UTF8_STRING)))
      (push (format "CLIPBOARD-951 %s-OWN %S"
                    tag
                    (if (stringp own) (append own nil) own))
            lines))
    (with-temp-file ready
      (insert "ready\n"))
    (neomacs-clipboard-crlf-probe--wait-for-file go 25.0)
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    ;; Yield to the display loop so Winit receives the foreign selection
    ;; offer.  The read itself must answer from the source's `cancelled`
    ;; ownership, not from the cached own kill.
    (sit-for 0.5)
    (let ((after (let ((inhibit-eol-conversion t))
                   (gui-get-selection selection 'UTF8_STRING))))
      (push (format "CLIPBOARD-951 %s-AFTER-FOREIGN %S"
                    tag
                    (if (stringp after) (append after nil) after))
            lines))
    lines))

(defun neomacs-clipboard-crlf-probe--run-review-rejected-then-foreign (lines)
  "Two CLIPBOARD stores under one input serial, then a foreign takeover."
  (let ((ready (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_READY")
                   (error "NEOMACS_CLIPBOARD_PUBLISH_READY is unset")))
        (go (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_DONE")
                (error "NEOMACS_CLIPBOARD_PUBLISH_DONE is unset"))))
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    (gui-set-selection 'CLIPBOARD "neomacs-first")
    (sit-for 0.5)
    ;; Same input serial: Weston silently ignores this store.
    (gui-set-selection 'CLIPBOARD "neomacs-second")
    (sit-for 0.5)
    (let ((own (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
      (push (format "CLIPBOARD-951 REVIEW-REJ-OWN %S" own) lines))
    (with-temp-file ready (insert "ready\n"))
    (neomacs-clipboard-crlf-probe--wait-for-file go 25.0)
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    (sit-for 0.5)
    (let ((after (let ((inhibit-eol-conversion t))
                   (gui-get-selection 'CLIPBOARD 'UTF8_STRING))))
      (push (format "CLIPBOARD-951 REVIEW-REJ-AFTER-FOREIGN %S"
                    (if (stringp after) (substring-no-properties after) after))
            lines))
    lines))

(defun neomacs-clipboard-crlf-probe--run-review-disown-unfocused (lines)
  "Store CLIPBOARD, lose focus to an external window, disown, then read back."
  (let* ((ready (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_READY")
                    (error "NEOMACS_CLIPBOARD_PUBLISH_READY is unset")))
         (go (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_DONE")
                 (error "NEOMACS_CLIPBOARD_PUBLISH_DONE is unset")))
         (disowned (concat ready ".disowned")))
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    (gui-set-selection 'CLIPBOARD "neomacs-own-kill")
    (let ((own (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
      (push (format "CLIPBOARD-951 REVIEW-DISOWN-OWN %S" own) lines))
    (with-temp-file ready (insert "ready\n"))
    ;; The external window maps and takes keyboard focus before signaling GO.
    (neomacs-clipboard-crlf-probe--wait-for-file go 25.0)
    (neomacs-clipboard-crlf-probe--wait-for-focus-loss 10.0)
    (push (format "CLIPBOARD-951 REVIEW-DISOWN-FOCUS %S"
                  (frame-focus-state))
          lines)
    (let ((reply (condition-case err
                     (gui-set-selection 'CLIPBOARD nil)
                   (error (list 'error err)))))
      (push (format "CLIPBOARD-951 REVIEW-DISOWN-REPLY %S" reply) lines))
    (let ((during (let ((inhibit-eol-conversion t))
                    (gui-get-selection 'CLIPBOARD 'UTF8_STRING))))
      (push (format "CLIPBOARD-951 REVIEW-DISOWN-DURING %S"
                    (if (stringp during) (substring-no-properties during) during))
            lines))
    (with-temp-file disowned (insert "disowned\n"))
    (neomacs-clipboard-crlf-probe--wait-for-focus 20.0)
    (sit-for 0.3)
    (let ((raw (condition-case err
                   (and (fboundp 'neomacs-clipboard-get)
                        (neomacs-clipboard-get))
                 (error (list 'error err)))))
      (push (format "CLIPBOARD-951 REVIEW-DISOWN-AFTER-RAW %S %S"
                    (if (stringp raw) (get-text-property 0 'foreign-selection raw) raw)
                    (if (stringp raw) (length raw) 'no-string))
            lines))
    (let ((after (let ((inhibit-eol-conversion t))
                   (gui-get-selection 'CLIPBOARD 'UTF8_STRING))))
      (push (format "CLIPBOARD-951 REVIEW-DISOWN-AFTER %S"
                    (if (stringp after) (substring-no-properties after) after))
            lines))
    lines))

(defun neomacs-clipboard-crlf-probe--run-review-stalled-reader (lines)
  "Own a 2 MiB CLIPBOARD, let an external reader stall, then time an own read."
  (let ((ready (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_READY")
                   (error "NEOMACS_CLIPBOARD_PUBLISH_READY is unset")))
        (go (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_DONE")
                (error "NEOMACS_CLIPBOARD_PUBLISH_DONE is unset"))))
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    (gui-set-selection 'CLIPBOARD (make-string (* 2 1024 1024) ?x))
    (with-temp-file ready (insert "ready\n"))
    (neomacs-clipboard-crlf-probe--wait-for-file go 25.0)
    (let* ((t0 (float-time))
           (own (condition-case err
                    (gui-get-selection 'CLIPBOARD 'UTF8_STRING)
                  (error (list 'error err))))
           (ms (round (* 1000 (- (float-time) t0)))))
      (push (format "CLIPBOARD-951 REVIEW-STALL-READ %S %d"
                    (if (stringp own) (length own) own)
                    ms)
            lines))
    (let* ((t0 (float-time))
           (own (condition-case err
                    (gui-get-selection 'CLIPBOARD 'UTF8_STRING)
                  (error (list 'error err))))
           (ms (round (* 1000 (- (float-time) t0)))))
      (push (format "CLIPBOARD-951 REVIEW-STALL-READ2 %S %d"
                    (if (stringp own) (length own) own)
                    ms)
            lines))
    ;; Stay alive until the stalled reader has seen Neomacs's idle watchdog
    ;; drop the writer (it reports that as a closed write end). This keeps the
    ;; receipt from degenerating into "the process exited".
    (neomacs-clipboard-crlf-probe--wait-for-file (concat go ".dropped") 30.0)
    lines))

(defun neomacs-clipboard-crlf-probe--r4-env (name)
  (or (getenv name) (error "%s is unset" name)))

(defun neomacs-clipboard-crlf-probe--run-r4-dc-late-store (lines)
  "Own CLIPBOARD, let a data-control owner take it with a fresh serial, then
store again with no new input (older serial) and read twice."
  (let* ((ready (neomacs-clipboard-crlf-probe--r4-env "NEOMACS_CLIPBOARD_PUBLISH_READY"))
         (go (neomacs-clipboard-crlf-probe--r4-env "NEOMACS_CLIPBOARD_PUBLISH_DONE"))
         (late-ready (concat ready ".late"))
         (go2 (concat go ".2")))
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    (gui-set-selection 'CLIPBOARD "neomacs-first")
    (sit-for 0.5)
    (push (format "CLIPBOARD-951 R4DC-FIRST %S" (gui-get-selection 'CLIPBOARD 'UTF8_STRING)) lines)
    (with-temp-file ready (insert "ready\n"))
    (neomacs-clipboard-crlf-probe--wait-for-file go 25.0)
    (sit-for 0.5)
    (gui-set-selection 'CLIPBOARD "neomacs-late")
    (sit-for 0.5)
    (push (format "CLIPBOARD-951 R4DC-LATE-OWN %S"
                  (let ((v (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
                    (if (stringp v) (substring-no-properties v) v)))
          lines)
    (push (format "CLIPBOARD-951 R4DC-LATE-OWNER-P %S"
                  (and (gui-backend-selection-owner-p 'CLIPBOARD) t))
          lines)
    (with-temp-file late-ready (insert "ready\n"))
    (neomacs-clipboard-crlf-probe--wait-for-file go2 25.0)
    (sit-for 0.5)
    (push (format "CLIPBOARD-951 R4DC-AFTER-FOREIGN2 %S"
                  (let ((v (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
                    (if (stringp v) (substring-no-properties v) v)))
          lines)
    (push (format "CLIPBOARD-951 R4DC-AFTER-FOREIGN2-OWNER-P %S"
                  (and (gui-backend-selection-owner-p 'CLIPBOARD) t))
          lines)
    lines))

(defun neomacs-clipboard-crlf-probe--run-r4-burst (lines)
  "Ten kills under one input serial (a keyboard-macro shape), then read."
  (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
  (sit-for 0.3)
  (dotimes (i 10)
    (kill-new (format "burst-%d\r\nx" i)))
  (sit-for 0.5)
  (push (format "CLIPBOARD-951 R4BURST-GET %S"
                (let ((v (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
                  (if (stringp v) (append v nil) v)))
        lines)
  (push (format "CLIPBOARD-951 R4BURST-OWNER-P %S"
                (and (gui-backend-selection-owner-p 'CLIPBOARD) t))
        lines)
  (push (format "CLIPBOARD-951 R4BURST-SELVAL %S"
                (let ((v (gui-selection-value)))
                  (if (stringp v) (append v nil) v)))
        lines)
  (push (format "CLIPBOARD-951 R4BURST-CURRENT-KILL %S" (append (current-kill 0) nil)) lines)
  lines)

(defun neomacs-clipboard-crlf-probe--run-r4-disown-focus-only (lines)
  "Own CLIPBOARD, lose focus to a client that sets no selection, disown, refocus, read."
  (let* ((ready (neomacs-clipboard-crlf-probe--r4-env "NEOMACS_CLIPBOARD_PUBLISH_READY"))
         (go (neomacs-clipboard-crlf-probe--r4-env "NEOMACS_CLIPBOARD_PUBLISH_DONE"))
         (disowned (concat ready ".disowned")))
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    (gui-set-selection 'CLIPBOARD "neomacs-own-kill")
    (sit-for 0.5)
    (push (format "CLIPBOARD-951 R4DIS-OWN %S" (gui-get-selection 'CLIPBOARD 'UTF8_STRING)) lines)
    (with-temp-file ready (insert "ready\n"))
    (neomacs-clipboard-crlf-probe--wait-for-file go 25.0)
    (sit-for 1.0)
    (push (format "CLIPBOARD-951 R4DIS-FOCUS-BEFORE %S" (frame-focus-state)) lines)
    (push (format "CLIPBOARD-951 R4DIS-DISOWN %S"
                  (condition-case err (progn (gui-set-selection 'CLIPBOARD nil) 'ok)
                    (error (list 'error err))))
          lines)
    (with-temp-file disowned (insert "disowned\n"))
    (neomacs-clipboard-crlf-probe--wait-for-focus 20.0)
    (sit-for 0.5)
    (push (format "CLIPBOARD-951 R4DIS-AFTER %S" (gui-get-selection 'CLIPBOARD 'UTF8_STRING)) lines)
    (push (format "CLIPBOARD-951 R4DIS-AFTER-OWNER-P %S"
                  (and (gui-backend-selection-owner-p 'CLIPBOARD) t))
          lines)
    lines))

(defun neomacs-clipboard-crlf-probe--run-r5-focus-lost-before-sync (lines)
  "Store and signal before the store's sync can settle, then let a foreign
owner take CLIPBOARD and read after focus returns."
  (let* ((ready (neomacs-clipboard-crlf-probe--r4-env "NEOMACS_CLIPBOARD_PUBLISH_READY"))
         (go (neomacs-clipboard-crlf-probe--r4-env "NEOMACS_CLIPBOARD_PUBLISH_DONE"))
         (go2 (concat go ".2")))
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    (gui-set-selection 'CLIPBOARD "neomacs-early")
    (with-temp-file ready (insert "ready\n"))
    (neomacs-clipboard-crlf-probe--wait-for-file go 25.0)
    (neomacs-clipboard-crlf-probe--wait-for-focus-loss 10.0)
    ;; Publish the focus-loss receipt the external owner waits on before it
    ;; takes CLIPBOARD: the takeover is ordered after Neomacs processed the
    ;; focus change, not after a wall-clock settle.
    (with-temp-file (concat go ".focus-lost") (insert "focus-lost\n"))
    (neomacs-clipboard-crlf-probe--wait-for-file go2 25.0)
    (neomacs-clipboard-crlf-probe--wait-for-focus 20.0)
    (sit-for 0.3)
    (push (format "CLIPBOARD-951 R5FL-FOCUS %S" (frame-focus-state)) lines)
    (push (format "CLIPBOARD-951 R5FL-GET %S"
                  (let ((v (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
                    (if (stringp v) (substring-no-properties v) v)))
          lines)
    lines))

(defun neomacs-clipboard-crlf-probe--run-primary-own (lines)
  "Store and read PRIMARY in one process, with no external owner."
  (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
  (gui-set-selection 'PRIMARY "neomacs-own-primary")
  (let ((own (gui-get-selection 'PRIMARY 'UTF8_STRING)))
    (push (format "CLIPBOARD-951 REVIEW-PRIMARY-OWN %S"
                  (if (stringp own) (append own nil) own))
          lines))
  (push (format "CLIPBOARD-951 REVIEW-PRIMARY-OWNER %S"
                (and (gui-backend-selection-owner-p 'PRIMARY) t))
        lines)
  lines)

(defun neomacs-clipboard-crlf-probe--run-foreign-eol (lines)
  (let* ((u8 (gui-get-selection 'CLIPBOARD 'UTF8_STRING))
         (sv (gui-selection-value))
         (inhibit (let ((inhibit-eol-conversion t))
                    (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
         (unixcs (let ((selection-coding-system 'utf-8-unix))
                   (gui-get-selection 'CLIPBOARD 'UTF8_STRING))))
    (push (format "CLIPBOARD-951 FOREIGN-UTF8 %S"
                  (if (stringp u8) (append u8 nil) u8))
          lines)
    (push (format "CLIPBOARD-951 FOREIGN-SELVAL %S"
                  (if (stringp sv) (append sv nil) sv))
          lines)
    (push (format "CLIPBOARD-951 FOREIGN-INHIBIT-EOL %S"
                  (if (stringp inhibit) (append inhibit nil) inhibit))
          lines)
    (push (format "CLIPBOARD-951 FOREIGN-UNIX-CS %S"
                  (if (stringp unixcs) (append unixcs nil) unixcs))
          lines))
  (gui-set-selection 'CLIPBOARD "a\r\nb\r\n")
  (let ((own (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
    (push (format "CLIPBOARD-951 OWN-CRLF %S"
                  (if (stringp own) (append own nil) own))
          lines))
  lines)

(defun neomacs-clipboard-crlf-probe--run-kill-ring (lines)
  (let* ((probe-file (or (getenv "NEOMACS_CLIPBOARD_PROBE_FILE")
                         (error "NEOMACS_CLIPBOARD_PROBE_FILE is unset")))
         (expect-external (getenv "NEOMACS_CLIPBOARD_EXPECT_EXTERNAL_READ"))
         (publish-ready (getenv "NEOMACS_CLIPBOARD_PUBLISH_READY"))
         (publish-done (getenv "NEOMACS_CLIPBOARD_PUBLISH_DONE")))
    (when (and expect-external (not (string-empty-p expect-external)))
      (let ((ext (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
        (push (format "CLIPBOARD-951 EXTERNAL-READ %S"
                      (if (stringp ext) (append ext nil) ext))
              lines)))
    (with-current-buffer (find-file-noselect probe-file)
      (push (format "CLIPBOARD-951 BEFORE-CODING %S"
                    buffer-file-coding-system)
            lines)
      (push (format "CLIPBOARD-951 BEFORE-BYTES %S"
                    (append (buffer-substring-no-properties
                             (point-min) (point-max))
                            nil))
            lines)
      (goto-char 1)
      (kill-ring-save (line-beginning-position)
                      (progn (forward-line 1) (point)))
      (when (stringp (car kill-ring))
        (put-text-property 0 (length (car kill-ring))
                           'yank-handler '(insert)
                           (car kill-ring)))
      (goto-char 12)
      (yank)
      (push (format "CLIPBOARD-951 AFTER-YANK %S"
                    (append (buffer-substring-no-properties
                             (point-min) (point-max))
                            nil))
            lines)
      (push (format "CLIPBOARD-951 KILL-RING-ENTRY %S"
                    (append (or (car kill-ring) "") nil))
            lines)
      (push (format "CLIPBOARD-951 YANK-HANDLER-SURVIVED %S"
                    (and (stringp (car kill-ring))
                         (equal (get-text-property 0 'yank-handler
                                                   (car kill-ring))
                                '(insert))))
            lines)
      (push (format "CLIPBOARD-951 GUI-SELECTION-VALUE %S"
                    (let ((v (ignore-errors (gui-selection-value))))
                      (if (stringp v) (append v nil) v)))
            lines))
    (when (and publish-ready publish-done
               (not (string-empty-p publish-ready))
               (not (string-empty-p publish-done)))
      (with-temp-file publish-ready
        (insert "ready\n"))
      (neomacs-clipboard-crlf-probe--wait-for-file publish-done 25.0))
    (gui-set-selection 'CLIPBOARD "A\rB\n\rC\r\n\r\nD")
    (let ((mix (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
      (push (format "CLIPBOARD-951 MIXED-ROUNDTRIP %S"
                    (if (stringp mix) (append mix nil) mix))
            lines))
    (gui-set-selection 'CLIPBOARD "a\r\nb\r\n")
    (let ((own-crlf (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
      (push (format "CLIPBOARD-951 OWN-CRLF %S"
                    (if (stringp own-crlf) (append own-crlf nil) own-crlf))
            lines)))
  lines)

(defun neomacs-clipboard-crlf-probe--custom-mime-available-p (_selection _type value)
  "Availability predicate for the custom MIME target probe."
  (equal value "neomacs-custom"))

(defun neomacs-clipboard-crlf-probe--custom-mime-convert (_selection _type value)
  "Convert VALUE to raw bytes for `application/x-neomacs-custom'."
  (when (equal value "neomacs-custom")
    (string-to-unibyte "custom-payload")))

(defun neomacs-clipboard-crlf-probe--run-custom-mime-target (lines)
  "Publish a custom MIME target and keep it available for an external reader."
  (let ((ready (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_READY")
                   (error "NEOMACS_CLIPBOARD_PUBLISH_READY is unset")))
        (go (or (getenv "NEOMACS_CLIPBOARD_PUBLISH_DONE")
                (error "NEOMACS_CLIPBOARD_PUBLISH_DONE is unset"))))
    (neomacs-clipboard-crlf-probe--wait-for-focus 15.0)
    (let ((selection-converter-alist
           (cons '(application/x-neomacs-custom
                   neomacs-clipboard-crlf-probe--custom-mime-available-p
                   . neomacs-clipboard-crlf-probe--custom-mime-convert)
                 selection-converter-alist)))
      (gui-set-selection 'CLIPBOARD "neomacs-custom")
      (sit-for 0.5)
      (let ((local (gui-get-selection 'CLIPBOARD
                                      'application/x-neomacs-custom)))
        (push (format "CLIPBOARD-951 CUSTOM-LOCAL %S" local) lines))
      (with-temp-file ready
        (insert "ready\n"))
      (neomacs-clipboard-crlf-probe--wait-for-file go 25.0))
    lines))

(defun neomacs-clipboard-crlf-probe--run ()
  (let* ((out-file (or (getenv "NEOMACS_COMMIT_RESULT_FILE")
                       (error "NEOMACS_COMMIT_RESULT_FILE is unset")))
         (mode (or (getenv "NEOMACS_CLIPBOARD_PROBE_MODE") "kill-ring"))
         (lines nil))
    (condition-case err
        (progn
          (setq lines
                (cond
                 ((equal mode "foreign-eol")
                  (neomacs-clipboard-crlf-probe--run-foreign-eol lines))
                 ((equal mode "review-own-then-foreign")
                  (neomacs-clipboard-crlf-probe--run-own-then-foreign
                   lines 'CLIPBOARD "REVIEW"))
                 ((equal mode "review-primary-own-then-foreign")
                  (neomacs-clipboard-crlf-probe--run-own-then-foreign
                   lines 'PRIMARY "REVIEW-PRIMARY"))
                 ((equal mode "custom-mime-target")
                  (neomacs-clipboard-crlf-probe--run-custom-mime-target lines))
                 ((equal mode "review-rejected-then-foreign")
                  (neomacs-clipboard-crlf-probe--run-review-rejected-then-foreign lines))
                 ((equal mode "review-disown-unfocused")
                  (neomacs-clipboard-crlf-probe--run-review-disown-unfocused lines))
                 ((equal mode "review-stalled-reader")
                  (neomacs-clipboard-crlf-probe--run-review-stalled-reader lines))
                 ((equal mode "r4-dc-late-store")
                  (neomacs-clipboard-crlf-probe--run-r4-dc-late-store lines))
                 ((equal mode "r4-burst")
                  (neomacs-clipboard-crlf-probe--run-r4-burst lines))
                 ((equal mode "r4-disown-focus-only")
                  (neomacs-clipboard-crlf-probe--run-r4-disown-focus-only lines))
                 ((equal mode "r5-focus-lost-before-sync")
                  (neomacs-clipboard-crlf-probe--run-r5-focus-lost-before-sync lines))
                 ((equal mode "review-primary-own")
                  (neomacs-clipboard-crlf-probe--run-primary-own lines))
                 ((equal mode "weston-two-reads")
                  (neomacs-clipboard-crlf-probe--run-weston-two-reads lines))
                 (t
                  (neomacs-clipboard-crlf-probe--run-kill-ring lines))))
          (push "CLIPBOARD-CRLF-PASS" lines))
      (error
       (push (format "CLIPBOARD-951 ERROR %S" err) lines)))
    (make-directory (file-name-directory out-file) t)
    (with-temp-file out-file
      (insert (mapconcat #'identity (nreverse lines) "\n") "\n"))
    (kill-emacs 0)))

(run-at-time 1.0 nil #'neomacs-clipboard-crlf-probe--run)

;;; clipboard-crlf-probe.el ends here
