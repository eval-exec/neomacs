;;; x11-selection-owner-probe.el --- Attested GNU X11 selection-owner oracle probe -*- lexical-binding: t -*-

;; Modes selected by `NEOMACS_X11_SEL_MODE':
;; 1. `ownership': checks `x-selection-owner-p' and `x-selection-exists-p' across
;;    vacant -> own -> foreign takeover -> re-own -> disown for CLIPBOARD & PRIMARY.
;; 2. `legacy-and-primary': reads a foreign legacy STRING-only CLIPBOARD peer
;;    (verifying EOL decoding, inhibit-eol-conversion, and `foreign-selection'
;;    actual-type tag), then verifies Bug#11772 foreign-PRIMARY guard and
;;    own-PRIMARY republishing on `deactivate-mark'.
;; 3. `incr': reads a 320 KiB INCR payload from an external X11 peer, then
;;    publishes a 320 KiB UTF-8 + CRLF payload for an external X11 INCR reader.
;; 4. `reentrant': owns PRIMARY while requesting CLIPBOARD from a peer that
;;    fetches our PRIMARY before replying to CLIPBOARD (must not deadlock).

(defun neomacs-x11-sel-probe--wait-for-file (path timeout-secs)
  (let ((deadline (+ (float-time) timeout-secs)))
    (while (and (not (file-exists-p path))
                (< (float-time) deadline))
      (sit-for 0.05))))

(defun neomacs-x11-sel-probe--owner-tuple ()
  (list (and (x-selection-owner-p 'CLIPBOARD) t)
        (and (x-selection-exists-p 'CLIPBOARD) t)
        (and (x-selection-owner-p 'PRIMARY) t)
        (and (x-selection-exists-p 'PRIMARY) t)))

(defun neomacs-x11-sel-probe--run-ownership (lines)
  (let ((ready (getenv "NEOMACS_X11_SEL_READY"))
        (done (getenv "NEOMACS_X11_SEL_DONE")))
    (push (format "X11-SEL VACANT %S" (neomacs-x11-sel-probe--owner-tuple)) lines)
    (gui-set-selection 'CLIPBOARD "own-clip")
    (gui-set-selection 'PRIMARY "own-prim")
    (sit-for 0.05)
    (push (format "X11-SEL OWN %S" (neomacs-x11-sel-probe--owner-tuple)) lines)
    (gui-set-selection 'CLIPBOARD nil)
    (gui-set-selection 'PRIMARY nil)
    (sit-for 0.05)
    (push (format "X11-SEL DISOWN %S" (neomacs-x11-sel-probe--owner-tuple)) lines)
    (gui-set-selection 'CLIPBOARD "reown-clip")
    (gui-set-selection 'PRIMARY "reown-prim")
    (sit-for 0.05)
    (push (format "X11-SEL REOWN %S" (neomacs-x11-sel-probe--owner-tuple)) lines)
    (with-temp-file ready (insert "ready\n"))
    (neomacs-x11-sel-probe--wait-for-file done 15.0)
    (sit-for 0.05)
    (push (format "X11-SEL FOREIGN %S" (neomacs-x11-sel-probe--owner-tuple)) lines))
  lines)

(defun neomacs-x11-sel-probe--run-legacy-and-primary (lines)
  (let* ((decoded (gui-get-selection 'CLIPBOARD 'STRING))
         (raw-inhibit (let ((inhibit-eol-conversion t))
                        (gui-get-selection 'CLIPBOARD 'STRING)))
         (neo-tag (if (eq window-system 'neo)
                      (get-text-property
                       0 'foreign-selection
                       (gui-backend-get-selection 'CLIPBOARD 'UTF8_STRING))
                    'STRING)))
    (push (format "X11-SEL LEGACY-DECODED %S"
                  (if (stringp decoded) (append decoded nil) decoded))
          lines)
    (push (format "X11-SEL LEGACY-INHIBIT %S"
                  (if (stringp raw-inhibit) (append raw-inhibit nil) raw-inhibit))
          lines)
    (push (format "X11-SEL LEGACY-TAG %S" neo-tag) lines))
  ;; Foreign peer currently owns PRIMARY with "foreign-primary".
  ;; GNU Bug#11772 (`deactivate-mark', lisp/simple.el:7056-7068): must NOT overwrite
  ;; a foreign PRIMARY owner.
  (with-temp-buffer
    (insert "should-not-overwrite")
    (push-mark (point-min) t t)
    (goto-char (point-max))
    (deactivate-mark))
  (sit-for 0.05)
  (push (format "X11-SEL PRIMARY-FOREIGN-GUARD %S"
                (gui-get-selection 'PRIMARY 'UTF8_STRING))
        lines)
  ;; Now Emacs owns PRIMARY; `deactivate-mark' MUST republish "new".
  (gui-set-selection 'PRIMARY "old")
  (sit-for 0.05)
  (with-temp-buffer
    (insert "new")
    (push-mark (point-min) t t)
    (goto-char (point-max))
    (deactivate-mark))
  (sit-for 0.05)
  (push (format "X11-SEL PRIMARY-OWN-REPUBLISH %S"
                (gui-get-selection 'PRIMARY 'UTF8_STRING))
        lines)
  lines)

(defun neomacs-x11-sel-probe--run-incr (lines)
  (let* ((ready (getenv "NEOMACS_X11_SEL_READY"))
         (done (getenv "NEOMACS_X11_SEL_DONE"))
         (in-raw (let ((inhibit-eol-conversion t))
                   (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
         (in-dec (gui-get-selection 'CLIPBOARD 'UTF8_STRING))
         (cr-raw (let ((n 0))
                   (dotimes (i (length in-raw))
                     (when (= (aref in-raw i) ?\r) (setq n (1+ n))))
                   n))
         (cr-dec (let ((n 0))
                   (dotimes (i (length in-dec))
                     (when (= (aref in-dec i) ?\r) (setq n (1+ n))))
                   n)))
    (push (format "X11-SEL INCR-IN-RAW %d %d %S %S"
                  (length in-raw) cr-raw
                  (substring in-raw 0 (min 24 (length in-raw)))
                  (substring in-raw (max 0 (- (length in-raw) 24))))
          lines)
    (push (format "X11-SEL INCR-IN-DEC %d %d" (length in-dec) cr-dec) lines)
    ;; Publish a 320 KiB UTF-8 + CRLF payload back to the external X11 reader.
    (let* ((unit "out-h\u00e9llo-0123456789\r\n")
           (reps (1+ (/ (* 320 1024) (string-bytes unit))))
           (payload (apply #'concat (make-list reps unit))))
      (gui-set-selection 'CLIPBOARD payload)
      (with-temp-file ready (insert (format "%d\n" (string-bytes payload))))
      (neomacs-x11-sel-probe--wait-for-file done 15.0)
      (push (format "X11-SEL INCR-OUT-BYTES %d" (string-bytes payload)) lines)))
  lines)

(defun neomacs-x11-sel-probe--run-reentrant (lines)
  (let ((ready (getenv "NEOMACS_X11_SEL_READY"))
        (done (getenv "NEOMACS_X11_SEL_DONE")))
    (gui-set-selection 'PRIMARY "reentrant-prim\r\n")
    (sit-for 0.05)
    (with-temp-file ready (insert "ready\n"))
    (neomacs-x11-sel-probe--wait-for-file done 15.0)
    (let ((val (gui-get-selection 'CLIPBOARD 'UTF8_STRING)))
      (push (format "X11-SEL REENTRANT %S"
                    (if (stringp val) (append val nil) val))
            lines)))
  lines)

(defun neomacs-x11-sel-probe--run ()
  (let* ((out-file (or (getenv "NEOMACS_COMMIT_RESULT_FILE")
                       (error "NEOMACS_COMMIT_RESULT_FILE is unset")))
         (mode (or (getenv "NEOMACS_X11_SEL_MODE")
                   (error "NEOMACS_X11_SEL_MODE is unset")))
         (lines nil))
    (condition-case err
        (progn
          (setq lines
                (cond
                 ((equal mode "ownership")
                  (neomacs-x11-sel-probe--run-ownership lines))
                 ((equal mode "legacy-and-primary")
                  (neomacs-x11-sel-probe--run-legacy-and-primary lines))
                 ((equal mode "incr")
                  (neomacs-x11-sel-probe--run-incr lines))
                 ((equal mode "reentrant")
                  (neomacs-x11-sel-probe--run-reentrant lines))
                 (t (error "Unknown NEOMACS_X11_SEL_MODE: %S" mode))))
          (push "X11-SEL-PASS" lines))
      (error
       (push (format "X11-SEL ERROR %S" err) lines)))
    (make-directory (file-name-directory out-file) t)
    (with-temp-file out-file
      (insert (mapconcat #'identity (nreverse lines) "\n") "\n"))
    (kill-emacs 0)))

(run-at-time 1.0 nil #'neomacs-x11-sel-probe--run)

;;; x11-selection-owner-probe.el ends here
