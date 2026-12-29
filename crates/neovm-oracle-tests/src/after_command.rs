//! Oracle parity tests for what `command_loop_1` (src/keyboard.c) does around
//! one command: the hooks, the prefix argument, the active region and PRIMARY.

use crate::common::assert_oracle_parity_expect;

/// `(ac BINDINGS COMMAND [KEYS])` runs COMMAND from a key in a fresh buffer
/// with BINDINGS, on a terminal that says it can set the selection. It gives
/// the outcome, the calls that Lisp saw, and the mark's state.
const AC: &str = r#"(require 'cl-lib)
  (defvar ac-log nil)
  (defun ac-note (&rest x) (push x ac-log))
  (defmacro ac (bindings command &optional keys)
    `(let ((ac-log nil) (buffer (generate-new-buffer "ac")))
       (save-window-excursion
         (switch-to-buffer buffer)
         (insert "abcdef")
         (goto-char 3)
         (use-local-map (make-sparse-keymap))
         (define-key (current-local-map) "x" ,command)
         (define-key (current-local-map) "y" 'ignore)
         (set-terminal-parameter nil 'xterm--set-selection t)
         (cl-letf (((symbol-function 'gui-set-selection)
                    (lambda (&rest args) (ac-note 'set args))))
           (let* ((tty-select-active-regions t) (transient-mark-mode t)
                  (select-active-regions t) (mark-even-if-inactive t)
                  (selection-inhibit-update-commands '(handle-switch-frame))
                  (region-extract-function
                   (lambda (_) (buffer-substring (region-beginning) (region-end))))
                  (post-select-region-hook (list (lambda (x) (ac-note 'post-select x))))
                  (activate-mark-hook nil) (deactivate-mark-hook nil)
                  (post-command-hook nil) (pre-command-hook nil)
                  (delayed-warnings-list nil)
                  (saved-region-selection 'saved)
                  ,@bindings)
             (let ((outcome (condition-case err
                                (progn (execute-kbd-macro ,(or keys "x")) 'ok)
                              (error err))))
               (list outcome (nreverse ac-log)
                     transient-mark-mode mark-active saved-region-selection
                     (point))))))))
  (defmacro ac-mark (&rest body)
    `(lambda () (interactive) (set-mark 5) ,@body))"#;

fn with_ac(body: &str) -> String {
    format!("(progn {AC} {body})")
}

#[test]
fn oracle_after_command_select_active_regions_by_transient_mark_mode() {
    assert_oracle_parity_expect(
        &with_ac(
            r#"(let (rows)
                 (dolist (mode '(nil t only identity lambda (only) (only . t) (foo)))
                   (dolist (which '(nil t only))
                     (push (list mode which
                                 (ac ((transient-mark-mode mode)
                                      (select-active-regions which))
                                     (ac-mark)))
                           rows)))
                 (nreverse rows))"#,
        ),
        expect_test::expect![[
            r#""OK ((nil nil (ok nil nil t nil 3)) (nil t (ok nil nil t nil 3)) (nil only (ok nil nil t nil 3)) (t nil (ok nil t t nil 3)) (t t (ok ((set (PRIMARY \"cd\")) (post-select \"cd\")) t t nil 3)) (t only (ok nil t t nil 3)) (only nil (ok nil identity t nil 3)) (only t (ok ((set (PRIMARY \"cd\")) (post-select \"cd\")) identity t nil 3)) (only only (ok nil identity t nil 3)) (identity nil (ok nil nil t nil 3)) (identity t (ok nil nil t nil 3)) (identity only (ok nil nil t nil 3)) (lambda nil (ok nil lambda t nil 3)) (lambda t (ok ((set (PRIMARY \"cd\")) (post-select \"cd\")) lambda t nil 3)) (lambda only (ok nil lambda t nil 3)) ((only) nil (ok nil (only) t nil 3)) ((only) t (ok ((set (PRIMARY \"cd\")) (post-select \"cd\")) (only) t nil 3)) ((only) only (ok ((set (PRIMARY \"cd\")) (post-select \"cd\")) (only) t nil 3)) ((only . t) nil (ok nil (only . t) t nil 3)) ((only . t) t (ok ((set (PRIMARY \"cd\")) (post-select \"cd\")) (only . t) t nil 3)) ((only . t) only (ok ((set (PRIMARY \"cd\")) (post-select \"cd\")) (only . t) t nil 3)) ((foo) nil (ok nil (foo) t nil 3)) ((foo) t (ok ((set (PRIMARY \"cd\")) (post-select \"cd\")) (foo) t nil 3)) ((foo) only (ok nil (foo) t nil 3)))""#
        ]],
    );
}

#[test]
fn oracle_after_command_terminal_must_be_able_to_set_the_selection() {
    assert_oracle_parity_expect(
        &with_ac(
            r#"(list (ac () (ac-mark))
                     (ac ((tty-select-active-regions nil)) (ac-mark))
                     (ac () (ac-mark (set-terminal-parameter nil 'xterm--set-selection nil))))"#,
        ),
        expect_test::expect![[
            r#""OK ((ok ((set (PRIMARY \"cd\")) (post-select \"cd\")) t t nil 3) (ok nil t t nil 3) (ok nil t t nil 3))""#
        ]],
    );
}

/// The step reads variables in C, so these Lisp functions are not asked.
#[test]
fn oracle_after_command_does_not_ask_lisp_about_the_region() {
    assert_oracle_parity_expect(
        &with_ac(
            r#"(cl-letf (((symbol-function 'display-selections-p)
                          (lambda (&rest _) (ac-note 'display-selections-p) nil))
                         ((symbol-function 'region-active-p)
                          (lambda () (ac-note 'region-active-p) nil)))
                 (ac () (ac-mark)))"#,
        ),
        expect_test::expect![[
            r#""OK (ok ((region-active-p) (set (PRIMARY \"cd\")) (post-select \"cd\")) t t nil 3)""#
        ]],
    );
}

#[test]
fn oracle_after_command_region_text_and_inhibiting_commands() {
    assert_oracle_parity_expect(
        &with_ac(
            r#"(append
                 (mapcar (lambda (text)
                           (ac ((region-extract-function (lambda (_) text))) (ac-mark)))
                         '("" nil "t" (1 2) [1] 42 (1 . 2)))
                 (list (ac ((region-extract-function nil)) (ac-mark))
                       (ac () (ac-mark (setq this-command 'handle-switch-frame)))
                       (ac ((selection-inhibit-update-commands 7)) (ac-mark))
                       (ac () (lambda () (interactive) (setq mark-active t)))
                       (ac ((post-select-region-hook (list (lambda (_) (error "hook")))))
                           (ac-mark))))"#,
        ),
        expect_test::expect![[
            r#""OK ((ok ((post-select \"\")) t t nil 3) (ok ((post-select nil)) t t nil 3) (ok ((set (PRIMARY \"t\")) (post-select \"t\")) t t nil 3) (ok ((set (PRIMARY (1 2))) (post-select (1 2))) t t nil 3) (ok ((set (PRIMARY [1])) (post-select [1])) t t nil 3) ((wrong-type-argument sequencep 42) nil t t saved 3) ((wrong-type-argument listp 2) nil t t saved 3) ((void-function nil) nil t t saved 3) (ok nil t t nil 3) ((wrong-type-argument listp 7) nil t t saved 3) (ok nil t t nil 3) ((error \"hook\") ((set (PRIMARY \"cd\"))) t t saved 3))""#
        ]],
    );
}

/// `activate-mark-hook` runs when the command, or a hook around it, changed
/// the buffer or switched to another one.
#[test]
fn oracle_after_command_activate_mark_hook() {
    assert_oracle_parity_expect(
        &with_ac(
            r#"(cl-macrolet
                   ((with-hook (bindings command)
                      `(ac ((activate-mark-hook
                             (list (lambda () (ac-note 'activate (buffer-size)))))
                            ,@bindings)
                           ,command))
                    (edit () '(progn (insert "z") (setq deactivate-mark nil))))
                 (list (with-hook () (ac-mark))
                       (with-hook () (ac-mark (edit)))
                       (with-hook ((select-active-regions nil)) (ac-mark (edit)))
                       (with-hook () (ac-mark (insert "z")))
                       (with-hook ((pre-command-hook (list (lambda () (edit))))) (ac-mark))
                       (with-hook ((post-select-region-hook (list (lambda (_) (edit))))) (ac-mark))
                       (with-hook () (lambda () (interactive)
                                       (set-buffer (generate-new-buffer "ac2"))
                                       (insert "123456")
                                       (set-mark 2)
                                       (setq deactivate-mark nil)))
                       (ac ((activate-mark-hook (list (lambda () (error "hook")))))
                           (ac-mark (edit)))))"#,
        ),
        expect_test::expect![[
            r#""OK ((ok ((activate 6) (set (PRIMARY \"cd\")) (post-select \"cd\")) t t nil 3) (ok ((activate 6) (set (PRIMARY \"cd\")) (post-select \"cd\") (activate 7)) t t nil 4) (ok ((activate 6) (activate 7)) t t nil 4) (ok ((activate 6)) t nil nil 4) (ok ((activate 7) (set (PRIMARY \"c\")) (post-select \"c\") (activate 7)) t t nil 4) (ok ((activate 6) (set (PRIMARY \"cd\")) (activate 7)) t t nil 4) (ok ((activate 6) (set (PRIMARY \"23456\")) (post-select \"23456\") (activate 6)) t nil nil 3) ((error \"hook\") nil t t saved 3))""#
        ]],
    );
}

/// The command's key sequence is over when the region is extracted.
#[test]
fn oracle_after_command_keys_are_cleared_before_the_mark_step() {
    assert_oracle_parity_expect(
        &with_ac(
            r#"(ac ((region-extract-function
                     (lambda (_)
                       (ac-note (this-command-keys) (this-command-keys-vector)
                                (this-single-command-keys) (this-single-command-raw-keys)
                                last-repeatable-command)
                       "t"))
                    (post-command-hook (list (lambda () (ac-note (this-command-keys))))))
                   (progn (fset 'ac-command (ac-mark)) 'ac-command))"#,
        ),
        expect_test::expect![[
            r#""OK (ok ((\"\") (\"x\") (\"\" [] [] [120] ac-command) (set (PRIMARY \"t\")) (post-select \"t\")) t t nil 3)""#
        ]],
    );
}

#[test]
fn oracle_after_command_last_prefix_arg_is_set_before_post_command_hook() {
    assert_oracle_parity_expect(
        &with_ac(
            r#"(ac ((pre-command-hook
                     (list (lambda () (ac-note 'pre last-prefix-arg current-prefix-arg))))
                    (post-command-hook
                     (list (lambda () (ac-note 'post last-prefix-arg current-prefix-arg)))))
                   (lambda () (interactive) (setq prefix-arg 4 current-prefix-arg 9))
                   "xyy")"#,
        ),
        expect_test::expect![[
            r#""OK (ok ((post nil nil) (pre nil nil) (post 9 9) (pre 9 9) (post 4 4) (pre 4 4) (post nil nil)) t nil saved 3)""#
        ]],
    );
}

#[test]
fn oracle_after_command_processes_delayed_warnings() {
    assert_oracle_parity_expect(
        &with_ac(
            r#"(ac ((delayed-warnings-hook
                     (list (lambda ()
                             (ac-note 'warn delayed-warnings-list last-command)
                             (setq delayed-warnings-list nil))))
                    (post-command-hook
                     (list (lambda ()
                             (ac-note 'post)
                             (when (eq this-command 'ignore)
                               (push '(late "w") delayed-warnings-list))))))
                   (progn (fset 'ac-command
                                (lambda () (interactive)
                                  (push '(early "w") delayed-warnings-list)))
                          'ac-command)
                   "xy")"#,
        ),
        expect_test::expect![[
            r#""OK (ok ((post) (post) (warn ((early \"w\")) nil) (post) (warn ((late \"w\")) ac-command)) t nil saved 3)""#
        ]],
    );
}

/// The loop records point before `pre-command-hook`, which can also turn off
/// the point adjustment for the command.
#[test]
fn oracle_after_command_point_adjustment_starts_before_pre_command_hook() {
    assert_oracle_parity_expect(
        &with_ac(
            r#"(cl-flet ((hide () (put-text-property 2 6 'invisible t)))
                 (list (ac () (lambda () (interactive) (hide) (goto-char 4)))
                       (ac ((pre-command-hook
                             (list (lambda () (setq disable-point-adjustment t)))))
                           (lambda () (interactive) (hide) (goto-char 4)))
                       (ac ((pre-command-hook (list (lambda () (hide) (goto-char 4)))))
                           (lambda () (interactive)))
                       (ac ((pre-command-hook (list (lambda () (hide) (goto-char 4)))))
                           (lambda () (interactive) (goto-char 3)))))"#,
        ),
        expect_test::expect![[
            r#""OK ((ok nil t nil saved 6) (ok nil t nil saved 4) (ok nil t nil saved 6) (ok nil t nil saved 3))""#
        ]],
    );
}

/// `post-command-hook` runs in the buffer that the command left current.
#[test]
fn oracle_after_command_keeps_the_buffer_of_the_command() {
    assert_oracle_parity_expect(
        &with_ac(
            r#"(ac ((pre-command-hook (list (lambda () (ac-note 'pre (buffer-size)))))
                    (post-command-hook (list (lambda () (ac-note 'post (buffer-size))))))
                   (lambda () (interactive)
                     (set-buffer (generate-new-buffer "ac3")) (insert "12"))
                   "xy")"#,
        ),
        expect_test::expect![[
            r#""OK (ok ((post 6) (pre 6) (post 2) (pre 6) (post 6)) t nil saved 3)""#
        ]],
    );
}

/// `Fdiscard_input` ends the definition of a keyboard macro.
#[test]
fn oracle_after_command_discard_input_ends_a_macro_definition() {
    assert_oracle_parity_expect(
        r#"(let ((last-kbd-macro 'before) (unread-command-events (list ?a)) rows)
             (push (list (discard-input) unread-command-events defining-kbd-macro
                         last-kbd-macro)
                   rows)
             (start-kbd-macro nil)
             (push (list (and defining-kbd-macro t) last-kbd-macro) rows)
             (setq unread-command-events (list ?b))
             (push (list (discard-input) unread-command-events defining-kbd-macro
                         last-kbd-macro)
                   rows)
             (nreverse rows))"#,
        expect_test::expect![[r#""OK ((nil nil nil before) (t before) (nil nil nil []))""#]],
    );
}
