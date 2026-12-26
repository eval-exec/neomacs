;;; gnu-c-calls-into-lisp-probes.el --- probes for docs/audit/gnu-c-calls-into-lisp.md  -*- lexical-binding: t -*-
;;
;; Each probe is one form under a `;;; probe: ID' line.
;; scripts/audit/run-lisp-call-probes.sh runs each in a fresh
;; `emacs -Q --batch' and prints what it printed.

;;; probe: a01-intp
(progn (fset 'interactive-p (lambda () 'cell)) (print (condition-case e (funcall (make-byte-code '() "\164\207" [] 1)) (error (list 'err e)))))

;;; probe: a01b-op141
(print (condition-case e (with-temp-buffer (let ((orig (current-buffer)) (other (get-buffer-create "neovm--bc-other"))) (eq orig (funcall (make-byte-code '() "\141\300\161\210\051\160\207" (vector other) 3))))) (error (list 'err e))))

;;; probe: a02-si0
(with-temp-buffer (let (log) (fset 'undo-auto-amalgamate (lambda () (push 'amalg log))) (let ((post-self-insert-hook (list (lambda () (push 'post log))))) (self-insert-command 0 ?a)) (print (nreverse log))))

;;; probe: a02b-autofill
(with-temp-buffer (setq-local auto-fill-function #'ignore) (fset 'internal-auto-fill (lambda () t)) (self-insert-command 1 ?\s) (print undo-auto--this-command-amalgamating))

;;; probe: a03-oclo
(progn (fset 'oclosure-interactive-form (lambda (_f) (error "boom"))) (print (condition-case e (interactive-form (make-byte-code '() "\300\207" [1] 1 'tag)) (error (list 'err e)))))

;;; probe: a04-doc
(progn (defun my-nodoc () nil) (let (log) (fset 'substitute-command-keys (lambda (s &rest _) (push (list 'called s) log) s)) (documentation 'my-nodoc) (print log)))

;;; probe: a04b-docunb
(progn (fmakunbound 'function-documentation) (print (condition-case e (documentation 'car t) (error e))))

;;; probe: a05-dvalias
(let (log) (fset 'display-warning (lambda (&rest a) (push a log))) (defvar dw-a 1) (defvar dw-b 2) (defvaralias 'dw-a 'dw-b) (print log))

;;; probe: a06-undoable
(print (with-temp-buffer (buffer-enable-undo) (let ((orig (symbol-function 'undo-auto--undoable-change))) (fmakunbound 'undo-auto--undoable-change) (prog1 (condition-case e (progn (insert "x") 'ok) (error e)) (fset 'undo-auto--undoable-change orig)))))

;;; probe: a09-boundary
(progn (fset 'undo-auto--add-boundary (lambda () (error "boom"))) (execute-kbd-macro "a") (message "survived %S" (buffer-string)))

;;; probe: a09b-nilcmd
(let (log) (fset 'undo-auto--add-boundary (lambda () (push 'boundary log))) (fset 'undefined (lambda () (interactive) (push 'undefined log))) (let ((pre-command-hook (list (lambda () (setq this-command nil))))) (execute-kbd-macro "a")) (print (nreverse log)))

;;; probe: a10-deact
(progn (fset 'deactivate-mark (lambda (&rest _) (error "boom"))) (global-set-key [f5] (lambda () (interactive) (set-mark (point)) (setq deactivate-mark t))) (execute-kbd-macro [f5]) (message "survived"))

;;; probe: a12-helpform
(let (log) (fset 'help-form-show (lambda () (push 'shown log))) (let ((help-form t) (unread-command-events (list help-char ?a))) (print (list (read-char) log))))

;;; probe: a13-readt
(let (log) (fset (quote read-minibuffer) (lambda (&rest a) (push a log) (quote cell))) (print (list (read t) log)))

;;; probe: a14-charname
(let (log) (fset 'char-from-name (lambda (&rest a) (push a log) ?Z)) (print (list (read "?\\N{NOT A REAL NAME}") log)))

;;; probe: a15-mapkm
(let ((m (make-sparse-keymap)) log) (define-key m "b" 'b) (define-key m "a" 'a) (fset 'map-keymap-sorted (lambda (&rest a) (push 'sorted log))) (map-keymap #'ignore m t) (print log))

;;; probe: a18-dbb
(with-temp-buffer (use-local-map (make-sparse-keymap)) (let (log) (fset 'help--describe-map-tree (lambda (_m _p _s _pre title &rest _) (push title log))) (let ((overriding-terminal-local-map (make-sparse-keymap))) (describe-buffer-bindings (current-buffer))) (print (list (length log) (and (seq-find (lambda (s) (string-search "Major Mode Bindings" s)) log) t)))))

;;; probe: a19-dale
(let ((f (make-temp-file "dale" nil ".el" ";; -*- lexical-binding: t -*-\n(setq dale-x 1)"))) (fset 'do-after-load-evaluation (lambda (_f) (error "boom"))) (print (condition-case e (progn (load f nil t) 'no-error) (error e))))

;;; probe: a20-readpos
(progn (fset 'read-minibuffer (lambda (p &rest _) (list 'rebound p))) (print (read-positioning-symbols t)))

;;; probe: a22-propz
(with-temp-buffer (insert "(a b)") (setq-local parse-sexp-lookup-properties t) (setq-local syntax-propertize-function #'ignore) (fset 'internal--syntax-propertize (lambda (_p) (error "boom"))) (goto-char 1) (print (condition-case e (scan-lists 1 1 0) (error e))))

;;; probe: a23-ppss
(with-temp-buffer (emacs-lisp-mode) (insert "a ; b \" c\n") (let (log (orig (symbol-function 'syntax-ppss))) (fset 'syntax-ppss (lambda (&rest a) (push a log) (apply orig a))) (goto-char (point-max)) (forward-comment -1) (print (length log))))

;;; probe: b01-ras
(let (calls) (with-temp-buffer (setq buffer-auto-save-file-name "/tmp/probe-ras#") (advice-add 'rename-auto-save-file :override (lambda () (push 'ras calls))) (rename-buffer "probe-ras-2")) (print calls))

;;; probe: b02-uniq
(let (calls) (advice-add 'uniquify--rename-buffer-advice :before (lambda (&rest a) (push a calls))) (with-temp-buffer (rename-buffer "probe-u")) (print calls))

;;; probe: b03-scratch
(let (calls) (advice-add 'get-scratch-buffer-create :around (lambda (f) (push 'g calls) (funcall f))) (set-buffer (get-buffer-create "probe")) (kill-buffer "*scratch*") (let ((message-log-max nil)) (kill-buffer "*Messages*")) (other-buffer (current-buffer)) (print (list (and calls t) (and (get-buffer "*scratch*") (with-current-buffer "*scratch*" major-mode)))))

;;; probe: b05-delas
(let ((f (make-temp-file "kbas")) calls) (advice-add 'yes-or-no-p :override (lambda (&rest _) t)) (advice-add 'delete-auto-save-file-if-necessary :override (lambda (&rest _) (push 'del calls))) (setq kill-buffer-delete-auto-save-files t) (with-current-buffer (find-file-noselect f) (insert "x") (do-auto-save t) (kill-buffer)) (print calls))

;;; probe: b07-rename-exdev
(let* ((src (make-temp-file "rfsrc" t)) (dst (format "/dev/shm/rfdst-%d" (emacs-pid))) calls)
  (if (equal (file-attribute-device-number (file-attributes src))
             (file-attribute-device-number (file-attributes "/dev/shm")))
      (print 'inconclusive-same-filesystem)
    (advice-add 'copy-directory :before (lambda (&rest _) (push 'copy calls)))
    (advice-add 'delete-directory :before (lambda (&rest _) (push 'del calls)))
    (rename-file src dst)
    (print (nreverse calls))
    (delete-directory dst t)))

;;; probe: b07b-rename-file-exdev
(let* ((src (make-temp-file "rfsrc" nil nil "x")) (dst (format "/dev/shm/rfdst-%d" (emacs-pid))) calls)
  (if (equal (file-attribute-device-number (file-attributes src))
             (file-attribute-device-number (file-attributes "/dev/shm")))
      (print 'inconclusive-same-filesystem)
    (advice-add 'delete-file :before (lambda (&rest _) (push 'del calls)))
    (rename-file src dst)
    (print (list (nreverse calls) (file-exists-p dst) (file-exists-p src)))
    (delete-file dst)))

;;; probe: b08-gbwl
(let ((f (make-temp-file "ifc" nil nil "abc\n")) calls) (advice-add 'get-buffer-window-list :before (lambda (&rest a) (push a calls))) (with-temp-buffer (insert-file-contents f nil nil nil t)) (print (length calls)))

;;; probe: b09-lockname
(let ((create-lockfiles t) (f (make-temp-file "lk"))) (fmakunbound 'make-lock-file-name) (print (condition-case e (lock-file f) (error (car e)))))

;;; probe: b10-rwb
(let (calls) (advice-add 'record-window-buffer :before (lambda (&rest a) (push a calls))) (global-set-key [f5] (lambda () (interactive) (read-from-minibuffer "x: "))) (execute-kbd-macro [f5 ?a return]) (print (length calls)))

;;; probe: b11-aim
(let (calls) (advice-add 'activate-input-method :override (lambda (im) (push im calls))) (global-set-key [f5] (lambda () (interactive) (with-temp-buffer (setq current-input-method "probe-im") (read-from-minibuffer "x: " nil nil nil nil nil t)))) (execute-kbd-macro [f5 ?a return]) (print calls))

;;; probe: b13-hist
(let (calls r) (defvar probe-h nil) (advice-add 'add-to-history :before (lambda (&rest a) (push (car a) calls))) (global-set-key [f5] (lambda () (interactive) (read-from-minibuffer "x: " nil nil nil t))) (global-set-key [f6] (lambda () (interactive) (setq r (read-from-minibuffer "x: " nil nil nil 'probe-h)))) (execute-kbd-macro [f5 ?a return f6 ?b return]) (print (list calls (eq r (car probe-h)))))

;;; probe: b14-mb0
(print (with-current-buffer " *Minibuf-0*" major-mode))

;;; probe: b14b-mb-inactive-read
(let (calls) (advice-add 'minibuffer-inactive-mode :before (lambda (&rest _) (push (list (minibuffer-depth) (buffer-name)) calls))) (global-set-key [f5] (lambda () (interactive) (read-from-minibuffer "x: "))) (execute-kbd-macro [f5 ?a return]) (print (nreverse calls)))

;;; probe: b15-fprompt
(let (calls) (advice-add 'format-prompt :before (lambda (&rest a) (push a calls))) (setq buffer-name-history nil minibuffer-history nil) (global-set-key [f5] (lambda () (interactive) (read-buffer "B: " '("*scratch*" "x")))) (execute-kbd-macro [f5 return]) (print (list calls buffer-name-history)))

;;; probe: b17-msgmode
(let ((messages-buffer-name "*probe-log*")) (message "x") (print (with-current-buffer "*probe-log*" major-mode)))

;;; probe: b18-autosave-warning
(with-temp-buffer (insert "x") (setq buffer-auto-save-file-name "/nonexistent-neovm-dir/as") (fmakunbound 'display-warning) (print (list (condition-case e (progn (do-auto-save t) 'done) (error e)) (recent-auto-save-p))))

;;; probe: c02-dowi
(print (progn (split-window) (let ((n 0)) (advice-add 'window--pixel-to-total :before (lambda (&rest _) (setq n (1+ n)))) (delete-other-windows-internal) n)))

;;; probe: c02b-dowi-root
(print (progn (split-window) (split-window nil nil t) (let ((n 0)) (advice-add 'window--resize-root-window :before (lambda (&rest _) (setq n (1+ n)))) (delete-other-windows-internal (window-parent (selected-window))) n)))

;;; probe: c03-setsize
(print (progn (split-window) (let ((n 0)) (advice-add 'window--resize-root-window :before (lambda (&rest _) (setq n (1+ n)))) (set-frame-size nil 100 40) n)))

;;; probe: c04-deletable
(print (let* ((b (get-buffer-create "dw")) (w2 (split-window)) cfg (n 0)) (set-window-buffer w2 b) (set-window-dedicated-p w2 t) (setq cfg (current-window-configuration)) (delete-window w2) (kill-buffer b) (advice-add 'window-deletable-p :before (lambda (&rest _) (setq n (1+ n)))) (set-window-configuration cfg) (list n (length (window-list)))))

;;; probe: c05-rwb
(print (let ((n 0)) (advice-add 'record-window-buffer :before (lambda (&rest _) (setq n (1+ n)))) (set-window-buffer nil (get-buffer-create "rb")) n))

;;; probe: c05b-rwb-ins
(print (with-current-buffer "*scratch*" (set-window-buffer nil (current-buffer)) (setq-local window-point-insertion-type t) (set-window-buffer nil (get-buffer-create "rb")) (marker-insertion-type (nth 2 (car (window-prev-buffers))))))

;;; probe: c06-owfs
(print (progn (split-window) (let* ((log nil) (other-window-scroll-buffer (get-buffer-create "osb"))) (advice-add 'display-buffer :before (lambda (&rest a) (push (cdr a) log))) (list (window-buffer (other-window-for-scrolling)) log))))

;;; probe: c07-kbqw
(print (let ((kill-buffer-quit-windows t) (n 0)) (advice-add 'replace-buffer-in-windows :before (lambda (&rest _) (setq n (1+ n)))) (kill-buffer (get-buffer-create "kq")) n))

;;; probe: c08-op215-catch
(print (funcall (make-byte-code 0 "\300\301\215\207" [tag (throw 'tag 5)] 2)))

;;; probe: c09-op217-condcase
(print (funcall (make-byte-code 0 "\300\301\302\217\207" [nil (error "x") ((error 'caught))] 3)))

;;; probe: c10-op220-221-tob
(let (calls temp-buffer-show-function) (advice-add 'display-buffer :before (lambda (b &rest _) (push (buffer-name b) calls))) (print (list (funcall (make-byte-code 0 "\300\220\301\221\207" ["*tob*" 42] 2)) calls standard-output)))

;;; probe: c10b-op221-tob-show
(let ((buf (get-buffer-create "*tob2*")) calls temp-buffer-show-function) (advice-add 'display-buffer :before (lambda (b &rest _) (push (buffer-name b) calls))) (print (list (funcall (make-byte-code 0 "\301\030\301\302\221\207" (vector 'standard-output buf 42) 2)) calls standard-output)))
