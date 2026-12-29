//! Oracle parity tests for `call-interactively` (src/callint.c) and the C
//! readers that only it and Lisp call.

use crate::common::assert_oracle_parity_expect;

/// `(ci SPEC RECORD KEYS)` calls a command with the interactive string SPEC
/// and gives its arguments (or the error) with the recorded history.
const CI: &str = r#"(require 'cl-lib)
  (defun ci (spec &optional record keys)
    (let ((command-history nil))
      (fset 'ci-command
            `(lambda (&rest args) (interactive ,spec)
               (mapcar (lambda (arg)
                         (if (markerp arg) (list 'marker (marker-position arg)) arg))
                       args)))
      (list (condition-case err (call-interactively 'ci-command record keys)
              (error err))
            command-history)))"#;

fn with_ci(body: &str) -> String {
    format!("(progn {CI} {body})")
}

#[test]
fn oracle_call_interactively_reads_every_line_of_the_spec() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(let ((text-quoting-style 'grave))
                 (mapcar (lambda (spec) (list spec (ci spec t)))
                         '("" "i" "i\n" "i\n\ni" "\n" "+i" "-i" "-^i" "q" "é" "\351" "i\n*i")))"#,
        ),
        expect_test::expect![[
            r#""OK ((\"\" (nil ((ci-command)))) (\"i\" ((nil) ((ci-command nil)))) (\"i\\n\" ((nil) ((ci-command nil)))) (\"i\\n\\ni\" ((error \"Invalid control letter `\\n' (#o012, #x000a) in interactive calling string\") nil)) (\"\\n\" ((error \"Invalid control letter `\\n' (#o012, #x000a) in interactive calling string\") nil)) (\"+i\" ((error \"`+' is not used in `interactive' for ordinary commands\") nil)) (\"-i\" ((nil) ((ci-command nil)))) (\"-^i\" ((nil) ((ci-command nil)))) (\"q\" ((error \"Invalid control letter `q' (#o161, #x0071) in interactive calling string\") nil)) (\"é\" ((error \"Invalid control letter `é' (#o351, #x00e9) in interactive calling string\") nil)) (\"�\" ((error \"Invalid control letter `é' (#o351, #x00e9) in interactive calling string\") nil)) (\"i\\n*i\" ((error \"Invalid control letter `*' (#o052, #x002a) in interactive calling string\") nil)))""#
        ]],
    );
}

#[test]
fn oracle_call_interactively_records_what_the_user_answered() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(cl-letf (((symbol-function 'read-number) (lambda (&rest _) 7)))
                 (let (rows)
                   (dolist (spec '("n" "N" "p" "P" "p\nn" "Z" "U"))
                     (dolist (current-prefix-arg '(nil 3))
                       (unless (and (equal spec "Z") current-prefix-arg)
                         (push (list spec current-prefix-arg (ci spec) (ci spec t)) rows))))
                   (nreverse rows)))"#,
        ),
        expect_test::expect![[
            r#""OK ((\"n\" nil ((7) ((ci-command 7))) ((7) ((ci-command 7)))) (\"n\" 3 ((7) ((ci-command 7))) ((7) ((ci-command 7)))) (\"N\" nil ((7) ((ci-command 7))) ((7) ((ci-command 7)))) (\"N\" 3 ((3) nil) ((3) ((ci-command 3)))) (\"p\" nil ((1) nil) ((1) ((ci-command 1)))) (\"p\" 3 ((3) nil) ((3) ((ci-command 3)))) (\"P\" nil ((nil) nil) ((nil) ((ci-command nil)))) (\"P\" 3 ((3) nil) ((3) ((ci-command 3)))) (\"p\\nn\" nil ((1 7) ((ci-command 1 7))) ((1 7) ((ci-command 1 7)))) (\"p\\nn\" 3 ((3 7) ((ci-command 3 7))) ((3 7) ((ci-command 3 7)))) (\"Z\" nil ((nil) nil) ((nil) ((ci-command nil)))) (\"U\" nil ((nil) ((ci-command nil))) ((nil) ((ci-command nil)))) (\"U\" 3 ((nil) ((ci-command nil))) ((nil) ((ci-command nil)))))""#
        ]],
    );
}

/// A command that a later letter's reader runs can change the prefix
/// argument, but not the one this command received.
#[test]
fn oracle_call_interactively_keeps_its_prefix_argument() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(let ((current-prefix-arg 5))
                 (cl-letf (((symbol-function 'read-number)
                            (lambda (&rest _) (setq current-prefix-arg 9) 1)))
                   (ci "n\nP\np\nN")))"#,
        ),
        expect_test::expect![[r#""OK ((1 5 5 5) ((ci-command 1 5 5 5)))""#]],
    );
}

#[test]
fn oracle_call_interactively_region_and_mark() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(let (rows)
                 (dolist (spec '("r" "R" "m" "d\nr" "R\ni"))
                   (dolist (state '(active nomark inactive))
                     (with-temp-buffer
                       (insert "abcdef")
                       (goto-char 3)
                       (unless (eq state 'nomark) (set-mark 5))
                       (let ((transient-mark-mode t) (mark-even-if-inactive nil))
                         (setq mark-active (eq state 'active))
                         (push (list spec state (ci spec t)) rows)))))
                 (nreverse rows))"#,
        ),
        expect_test::expect![[
            r#""OK ((\"r\" active ((3 5) ((ci-command (region-beginning) (region-end))))) (\"r\" nomark ((error \"The mark is not set now, so there is no region\") nil)) (\"r\" inactive ((mark-inactive) nil)) (\"R\" active (((marker 3) (marker 5)) ((ci-command (use-region-beginning) (use-region-end))))) (\"R\" nomark ((nil nil) ((ci-command (use-region-beginning) (use-region-end))))) (\"R\" inactive ((nil nil) ((ci-command (use-region-beginning) (use-region-end))))) (\"m\" active ((5) ((ci-command (mark))))) (\"m\" nomark ((error \"The mark is not set now\") nil)) (\"m\" inactive ((mark-inactive) nil)) (\"d\\nr\" active ((3 3 5) ((ci-command (point) (region-beginning) (region-end))))) (\"d\\nr\" nomark ((error \"The mark is not set now, so there is no region\") nil)) (\"d\\nr\" inactive ((mark-inactive) nil)) (\"R\\ni\" active (((marker 3) (marker 5) nil) ((ci-command (use-region-beginning) (use-region-end) nil)))) (\"R\\ni\" nomark ((nil nil nil) ((ci-command (use-region-beginning) (use-region-end) nil)))) (\"R\\ni\" inactive ((nil nil nil) ((ci-command (use-region-beginning) (use-region-end) nil)))))""#
        ]],
    );
}

/// The positions are markers until every argument has been read, so a
/// reader that edits the buffer moves them.
#[test]
fn oracle_call_interactively_positions_follow_edits() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(let ((call (lambda (reader)
                              (with-temp-buffer
                                (insert "abcdef")
                                (goto-char 3)
                                (set-mark 5)
                                (cl-letf (((symbol-function 'read-number) reader))
                                  (ci "d\nm\nr\nn"))))))
                 (list (funcall call (lambda (&rest _) (goto-char 1) (insert "xx") 1))
                       (funcall call (lambda (&rest _) (kill-buffer (current-buffer)) 1))))"#,
        ),
        expect_test::expect![[
            r#""OK (((5 7 5 7 1) ((ci-command (point) (mark) (region-beginning) (region-end) 1))) ((error \"Marker does not point anywhere\") ((ci-command (point) (mark) (region-beginning) (region-end) 1))))""#
        ]],
    );
}

#[test]
fn oracle_call_interactively_read_only_buffers() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(let (rows)
                 (dolist (spec '("*" "*p" "*r" "*i" "*^p" "*p\nP"))
                   (dolist (record '(nil t))
                     (with-temp-buffer
                       (rename-buffer "ci-read-only" t)
                       (insert "abc")
                       (set-mark 1)
                       (setq buffer-read-only t)
                       (let ((result (ci spec record)))
                         (push (list spec record (if (bufferp (cadr (car result))) 'read-only result)
                                     (length (cadr result)))
                               rows)))))
                 (with-temp-buffer
                   (insert (propertize "abc" 'inhibit-read-only t))
                   (goto-char 2)
                   (setq buffer-read-only t)
                   (push (ci "*p") rows))
                 (nreverse rows))"#,
        ),
        expect_test::expect![[
            r#""OK ((\"*\" nil read-only 0) (\"*\" t read-only 1) (\"*p\" nil read-only 0) (\"*p\" t read-only 1) (\"*r\" nil read-only 0) (\"*r\" t read-only 1) (\"*i\" nil read-only 0) (\"*i\" t read-only 0) (\"*^p\" nil read-only 0) (\"*^p\" t read-only 0) (\"*p\\nP\" nil read-only 0) (\"*p\\nP\" t read-only 1) ((1) nil))""#
        ]],
    );
}

#[test]
fn oracle_call_interactively_invoking_events() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(let (rows)
                 (dolist (keys '([] [a] [(down-mouse-1 x)] [a (e1 1) b (e2 2)] "ab" (1)))
                   (dolist (spec '("e" "e\ne" "@e"))
                     (push (list keys spec (ci spec nil keys)
                                 (let ((inhibit-mouse-event-check t)) (ci spec nil keys)))
                           rows)))
                 (push (condition-case err
                           (call-interactively (lambda (e) (interactive "e") e) nil [a])
                         (error err))
                       rows)
                 (nreverse rows))"#,
        ),
        expect_test::expect![[
            r#""OK (([] \"e\" ((error \"ci-command must be bound to an event with parameters\") nil) ((error \"ci-command must be bound to an event with parameters\") nil)) ([] \"e\\ne\" ((error \"ci-command must be bound to an event with parameters\") nil) ((error \"ci-command must be bound to an event with parameters\") nil)) ([] \"@e\" ((error \"ci-command must be bound to an event with parameters\") nil) ((error \"ci-command must be bound to an event with parameters\") nil)) ([a] \"e\" ((error \"ci-command must be bound to an event with parameters\") nil) ((a) nil)) ([a] \"e\\ne\" ((error \"ci-command must be bound to an event with parameters\") nil) ((error \"ci-command must be bound to an event with parameters\") nil)) ([a] \"@e\" ((error \"ci-command must be bound to an event with parameters\") nil) ((a) nil)) ([(down-mouse-1 x)] \"e\" (((down-mouse-1 x)) nil) (((down-mouse-1 x)) nil)) ([(down-mouse-1 x)] \"e\\ne\" ((error \"ci-command must be bound to an event with parameters\") nil) ((error \"ci-command must be bound to an event with parameters\") nil)) ([(down-mouse-1 x)] \"@e\" (((down-mouse-1 x)) nil) (((down-mouse-1 x)) nil)) ([a (e1 1) b (e2 2)] \"e\" (((e1 1)) nil) ((a) nil)) ([a (e1 1) b (e2 2)] \"e\\ne\" (((e1 1) (e2 2)) nil) ((a (e1 1)) nil)) ([a (e1 1) b (e2 2)] \"@e\" (((e1 1)) nil) ((a) nil)) (\"ab\" \"e\" ((wrong-type-argument vectorp \"ab\") nil) ((wrong-type-argument vectorp \"ab\") nil)) (\"ab\" \"e\\ne\" ((wrong-type-argument vectorp \"ab\") nil) ((wrong-type-argument vectorp \"ab\") nil)) (\"ab\" \"@e\" ((wrong-type-argument vectorp \"ab\") nil) ((wrong-type-argument vectorp \"ab\") nil)) ((1) \"e\" ((wrong-type-argument vectorp (1)) nil) ((wrong-type-argument vectorp (1)) nil)) ((1) \"e\\ne\" ((wrong-type-argument vectorp (1)) nil) ((wrong-type-argument vectorp (1)) nil)) ((1) \"@e\" ((wrong-type-argument vectorp (1)) nil) ((wrong-type-argument vectorp (1)) nil)) (error \"command must be bound to an event with parameters\"))""#
        ]],
    );
}

#[test]
fn oracle_call_interactively_selects_the_event_window() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(let* ((log nil)
                      (mouse-leave-buffer-hook (list (lambda () (push 'leave log))))
                      (keys (lambda (window) (vector (list 'mouse-1 (list window 1)))))
                      (other (split-window)))
                 (unwind-protect
                     (list (progn (ci "@i" nil (funcall keys other))
                                  (eq (selected-window) other))
                           log
                           (ci "@i" nil (funcall keys (minibuffer-window)))
                           log)
                   (delete-other-windows)))"#,
        ),
        expect_test::expect![[
            r#""OK (t (leave) ((error \"Attempt to select inactive minibuffer window\") nil) (leave))""#
        ]],
    );
}

/// The command identity comes back before the call, and Lisp that reads an
/// argument can see which command asked.
#[test]
fn oracle_call_interactively_command_identity_and_bindings() {
    assert_oracle_parity_expect(
        r#"(progn
             (require 'cl-lib)
             (let* ((log nil)
                    (note (lambda (&rest values) (push values log)))
                    (clobber (lambda (&rest _)
                               (funcall note current-minibuffer-command
                                        enable-recursive-minibuffers)
                               (setq this-command 1 last-command 2 real-this-command 3
                                     this-original-command 4)
                               1))
                    (state (lambda (_)
                             (funcall note this-command last-command real-this-command
                                      this-original-command current-minibuffer-command
                                      command-debug-status enable-recursive-minibuffers))))
               (put 'ci-identity 'enable-recursive-minibuffers t)
               (dolist (spec '("n" (list (read-number "N: "))))
                 (fset 'ci-identity
                       `(lambda (n) (interactive ,spec) (funcall ',state n)))
                 (let ((this-command 'tc) (last-command 'lc) (real-this-command 'rc)
                       (this-original-command 'oc) (command-debug-status 'cds)
                       (enable-recursive-minibuffers nil))
                   (cl-letf (((symbol-function 'read-number) clobber))
                     (call-interactively 'ci-identity))))
               (nreverse log)))"#,
        expect_test::expect![[
            r#""OK ((tc t) (tc lc rc oc nil nil nil) (tc nil) (tc lc rc oc tc cds nil))""#
        ]],
    );
}

#[test]
fn oracle_call_interactively_with_a_spec_form() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(let (rows)
                 (dolist (form '((list 1 2) (list 'a "b" nil nil) nil 5 '(1 . 2) [1]
                                 (list nil nil) (list (list 1) t :k)
                                 (list (let ((unread-command-events (list ?a))) (read-event)))))
                   (dolist (record '(nil t))
                     (push (list form record (ci form record)) rows)))
                 (fset 'ci-fixed (lambda (a &optional b c d) (interactive (list 1 2 nil nil))
                                   (list a b c d)))
                 (let ((command-history nil))
                   (put 'ci-fixed 'interactive-args '((0 . (point)) (1 . "one")))
                   (call-interactively 'ci-fixed t)
                   (put 'ci-fixed 'interactive-args nil)
                   (call-interactively 'ci-fixed t)
                   (push command-history rows))
                 (nreverse rows))"#,
        ),
        expect_test::expect![[
            r#""OK (((list 1 2) nil ((1 2) nil)) ((list 1 2) t ((1 2) ((ci-command 1 2)))) ((list 'a \"b\" nil nil) nil ((a \"b\" nil nil) nil)) ((list 'a \"b\" nil nil) t ((a \"b\" nil nil) ((ci-command 'a \"b\" nil nil)))) (nil nil (nil nil)) (nil t (nil ((ci-command)))) (5 nil ((wrong-type-argument listp 5) nil)) (5 t ((wrong-type-argument sequencep 5) nil)) ('(1 . 2) nil ((wrong-type-argument listp 2) nil)) ('(1 . 2) t ((wrong-type-argument listp 2) nil)) ([1] nil ((wrong-type-argument listp [1]) nil)) ([1] t ((wrong-type-argument listp [1]) ((ci-command . [1])))) ((list nil nil) nil ((nil nil) nil)) ((list nil nil) t ((nil nil) ((ci-command nil nil)))) ((list (list 1) t :k) nil (((1) t :k) nil)) ((list (list 1) t :k) t (((1) t :k) ((ci-command '(1) t ':k)))) ((list (let ((unread-command-events (list 97))) (read-event))) nil ((97) ((ci-command 97)))) ((list (let ((unread-command-events (list 97))) (read-event))) t ((97) ((ci-command 97)))) ((ci-fixed 1 2) (ci-fixed (point) \"one\")))""#
        ]],
    );
}

#[test]
fn oracle_call_interactively_key_sequences_and_up_events() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(mapcar (lambda (events)
                         (let ((unread-command-events (append events '(?x ?y ?z))))
                           (list events (ci "kK: \nUU: \ncAfter %s %s: ")
                                 unread-command-events)))
                       '((?a) (down-mouse-1 mouse-1) (C-down-mouse-1 C-mouse-1)
                         ((down-mouse-1 (nil 1)) (mouse-1 (nil 1))) (f13)))"#,
        ),
        expect_test::expect![[
            r#""OK (((97) ((\"a\" nil 120) ((ci-command \"a\" nil 120))) (121 122)) ((down-mouse-1 mouse-1) (([down-mouse-1] [mouse-1] 120) ((ci-command [down-mouse-1] [mouse-1] 120))) (121 122)) ((C-down-mouse-1 C-mouse-1) (([C-down-mouse-1] [C-mouse-1] 120) ((ci-command [C-down-mouse-1] [C-mouse-1] 120))) (121 122)) (((down-mouse-1 (nil 1)) (mouse-1 (nil 1))) (([(down-mouse-1 (nil 1))] [(mouse-1 (nil 1))] 120) ((ci-command [(down-mouse-1 (nil 1))] [(mouse-1 (nil 1))] 120))) (121 122)) ((f13) (([f13] nil 120) ((ci-command [f13] nil 120))) (121 122)))""#
        ]],
    );
}

/// The C readers behind `a`, `C`, `v`, `z` and `Z` are `completing-read`.
#[test]
fn oracle_symbol_and_coding_system_readers_use_completing_read() {
    assert_oracle_parity_expect(
        &with_ci(
            r#"(let* ((calls nil)
                      (answers nil)
                      (completing-read-function
                       (lambda (&rest args)
                         (push (cons (cond ((eq (cadr args) obarray) 'obarray)
                                           ((eq (cadr args) coding-system-alist) 'coding))
                                     (cons (car args) (append (cddr args)
                                                              (list completion-ignore-case))))
                               calls)
                         (or (pop answers) "car")))
                      (rows (list (read-command "C: " 'ignore)
                                  (read-command "C: " '("a" "b"))
                                  (read-variable "V: " 'fill-column)
                                  (read-variable "V: ")
                                  (read-coding-system "Z: ")
                                  (read-coding-system "Z: " 'utf-8)
                                  (progn (setq answers (list "" "" "utf-8"))
                                         (read-non-nil-coding-system "Z: "))
                                  (ci "aF: \nCC %s: \nvV: \nzZ: ")
                                  (let ((current-prefix-arg 1))
                                    (setq answers (list "" "utf-8"))
                                    (ci "ZZ: ")))))
                 (list rows (nreverse calls)))"#,
        ),
        expect_test::expect![[
            r#""OK ((car car car car car car utf-8 ((car car car car) ((ci-command 'car 'car 'car 'car))) ((utf-8) ((ci-command 'utf-8)))) ((obarray \"C: \" commandp t nil nil \"ignore\" nil nil) (obarray \"C: \" commandp t nil nil (\"a\" \"b\") nil nil) (obarray \"V: \" custom-variable-p t nil custom-variable-history \"fill-column\" nil nil) (obarray \"V: \" custom-variable-p t nil custom-variable-history nil nil nil) (coding \"Z: \" nil t nil coding-system-history \"nil\" nil t) (coding \"Z: \" nil t nil coding-system-history \"utf-8\" nil t) (coding \"Z: \" nil t nil coding-system-history nil nil nil) (coding \"Z: \" nil t nil coding-system-history nil nil nil) (coding \"Z: \" nil t nil coding-system-history nil nil nil) (obarray \"F: \" fboundp t nil nil nil nil nil) (obarray \"C car: \" commandp t nil nil nil nil nil) (obarray \"V: \" custom-variable-p t nil custom-variable-history nil nil nil) (coding \"Z: \" nil t nil coding-system-history \"nil\" nil t) (coding \"Z: \" nil t nil coding-system-history nil nil nil) (coding \"Z: \" nil t nil coding-system-history nil nil nil)))""#
        ]],
    );
}
