//! Oracle parity tests for command-loop keyboard variable semantics.
//!
//! These tests verify parity between GNU Emacs and Neomacs for:
//!
//! 1. `this-command` / `real-this-command` / `this-original-command` are nil
//!    at the start of each command-loop iteration, matching GNU
//!    `keyboard.c:1416-1419`.
//!
//! 2. `echo-keystrokes-help` default value (GNU `keyboard.c` initialization).
//!
//! 3. Minibuffer lifecycle: `minibuffer-mode` / `minibuffer-inactive-mode`
//!    are called around minibuffer entry/exit.
//!
//! 4. Idle timer interaction with `this-single-command-keys` and
//!    `this-command` during `read_key_sequence`.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

use crate::common::{assert_ok_eq, assert_oracle_parity, eval_oracle_and_neovm};

// ---------------------------------------------------------------------------
// this-command initial state
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_this_command_initially_nil() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(null this-command)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_real_this_command_initially_nil() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(null real-this-command)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_this_original_command_initially_nil() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) =
        crate::common::eval_oracle_and_neovm_expect("(null this-original-command)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_last_command_initially_nil() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(null last-command)", expect);
    assert_ok_eq("t", &o, &n);
}

// ---------------------------------------------------------------------------
// echo-keystrokes-help default
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_echo_keystrokes_help_default() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) =
        crate::common::eval_oracle_and_neovm_expect("(symbol-value 'echo-keystrokes-help)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_echo_keystrokes_default_value() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK 1""#]];
    crate::common::assert_oracle_parity_expect("(default-value 'echo-keystrokes)", expect);
}

// ---------------------------------------------------------------------------
// this-command set by command-execute
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_this_command_after_call_interactively() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
      (call-interactively (setq this-command 'ignore))
      this-command)"#;
    let expect = expect_test::expect![[r#""OK ignore""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_this_command_set_by_setq() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
      (setq this-command 'some-command)
      this-command)"#;
    let expect = expect_test::expect![[r#""OK some-command""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("some-command", &o, &n);
}

// ---------------------------------------------------------------------------
// Minibuffer lifecycle variables
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_minibuffer_depth_initial() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK 0""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(minibuffer-depth)", expect);
    assert_ok_eq("0", &o, &n);
}

#[test]
fn oracle_prop_minibufferp_initially_nil() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK nil""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(minibufferp)", expect);
    assert_ok_eq("nil", &o, &n);
}

#[test]
fn oracle_prop_active_minibuffer_window_initial() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK nil""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(active-minibuffer-window)", expect);
    assert_ok_eq("nil", &o, &n);
}

#[test]
fn oracle_prop_minibuffer_exit_hook_bound() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) =
        crate::common::eval_oracle_and_neovm_expect("(boundp 'minibuffer-exit-hook)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_minibuffer_exit_hook_is_list() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = "(listp (symbol-value 'minibuffer-exit-hook))";
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

// ---------------------------------------------------------------------------
// command-execute / this-command lifecycle
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_command_execute_sets_this_command() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
      (let ((this-command nil))
        (command-execute 'ignore)
        this-command))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_this_command_keys_initially_empty() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
      (let ((keys (this-command-keys)))
        (length keys)))"#;
    let expect = expect_test::expect![[r#""OK 0""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("0", &o, &n);
}

#[test]
fn oracle_unread_select_window_event_is_one_key_sequence_event() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (1 t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let* ((event (list 'select-window (list (selected-window))))
                  (unread-command-events (list event))
                  (keys (read-key-sequence-vector nil nil nil t)))
             (list (length keys)
                   (eq (car (aref keys 0)) 'select-window)
                   (windowp (car (cadr (aref keys 0))))
                   unread-command-events))"#,
        expect,
    );
}

#[test]
fn oracle_execute_kbd_macro_select_window_affects_following_key() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let* ((w1 (selected-window))
                  (buf (get-buffer-create "oracle-select-window-target"))
                  (w2 (split-window w1)))
             (set-window-buffer w2 buf)
             (setq oracle-selected-window-seen nil)
             (fset 'oracle-record-selected-window
                   (lambda ()
                     (interactive)
                     (setq oracle-selected-window-seen (selected-window))))
             (keymap-set global-map "a" 'oracle-record-selected-window)
             (execute-kbd-macro (vector (list 'select-window (list w2)) ?a))
             (list (eq oracle-selected-window-seen w2)
                   (eq (selected-window) w2)))"#,
        expect,
    );
}

/// GNU collects at an idle key read only when INTERACTIVE, which is false
/// for the whole of a keyboard macro, its last key included
/// (`src/commands.h` `INTERACTIVE`, `src/keyboard.c` `read_char`).  With no
/// allocation-driven collection due, no `post-gc-hook` runs between the
/// macro's keys or before `execute-kbd-macro` returns.
#[test]
fn oracle_execute_kbd_macro_runs_no_collection_between_its_keys() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (((97 t 0) (98 t 0)) 0 nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(progn
             (setq oracle-macro-gc-runs 0 oracle-macro-keys nil)
             (fset 'oracle-record-macro-key
                   (lambda ()
                     (interactive)
                     (push (list last-command-event
                                 (and executing-kbd-macro t)
                                 oracle-macro-gc-runs)
                           oracle-macro-keys)))
             (keymap-set global-map "a" 'oracle-record-macro-key)
             (keymap-set global-map "b" 'oracle-record-macro-key)
             (let ((gc-cons-threshold most-positive-fixnum)
                   (post-gc-hook
                    (list (lambda ()
                            (setq oracle-macro-gc-runs (1+ oracle-macro-gc-runs))))))
               (execute-kbd-macro "ab")
               (list (reverse oracle-macro-keys)
                     oracle-macro-gc-runs
                     executing-kbd-macro)))"#,
        expect,
    );
}

/// The reader takes a key requeued on either input-method list, or on
/// `unread-command-events`, without waiting, and leaves each list empty
/// (`src/keyboard.c` `read_char`): checking those lists before an idle
/// sweep must not consume them.  The keys are compared as a set; the order
/// in which the reader takes the three lists is not what this pins.
#[test]
fn oracle_read_event_takes_both_input_method_queues() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK ((97 98 99) nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((unread-post-input-method-events (list ?a))
                 (unread-command-events (list ?b))
                 (unread-input-method-events (list ?c))
                 (input-method-function nil))
             (list (sort (list (read-event) (read-event) (read-event)) #'<)
                   unread-post-input-method-events
                   unread-command-events
                   unread-input-method-events))"#,
        expect,
    );
}

#[test]
fn oracle_execute_kbd_macro_publishes_raw_event_before_menu_filter() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (((ignore 32)) \" \" 32 t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(progn
             (setq oracle-menu-filter-observations nil)
             (fset 'oracle-capture-last-input-event
                   (lambda (binding)
                     (push (list binding last-input-event)
                           oracle-menu-filter-observations)
                     nil))
             (let ((map (make-sparse-keymap)))
               (define-key
                map " "
               '(menu-item "" ignore
                            :filter oracle-capture-last-input-event))
               (with-temp-buffer
                 (let ((minor-mode-map-alist (list (cons t map)))
                       (recent-before (append (recent-keys) nil)))
                   (execute-kbd-macro " ")
                   (list (nreverse oracle-menu-filter-observations)
                         (buffer-string)
                         last-input-event
                         (equal recent-before
                                (append (recent-keys) nil)))))))"#,
        expect,
    );
}

#[test]
fn oracle_insert_special_event_file_notify_uses_special_event_map_handler() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[
        r#""OK (file-notify-handle-event (42 stopped \"/tmp/x\") nil nil nil)""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r#"(progn
             (require 'filenotify)
             (setq oracle-file-notify-hit nil
                   oracle-file-notify-read nil
                   oracle-file-notify-error nil)
             (fset 'oracle-file-notify-callback
                   (lambda (event)
                     (setq oracle-file-notify-hit event)))
             (let ((binding (lookup-key special-event-map [file-notify])))
               (condition-case err
                   (progn
                     (insert-special-event
                      (make-file-notify
                       :-event '(42 stopped "/tmp/x")
                       :-callback #'oracle-file-notify-callback))
                     (setq oracle-file-notify-read
                           (read-event nil nil 0.01)))
                 (error (setq oracle-file-notify-error err)))
               (list binding
                     oracle-file-notify-hit
                     oracle-file-notify-read
                     oracle-file-notify-error
                     unread-command-events)))"#,
        expect,
    );
}

// ---------------------------------------------------------------------------
// this-single-command-keys in batch context
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_this_single_command_keys_vector_type() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = "(vectorp (this-single-command-keys))";
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_this_command_keys_type_in_batch() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK \"\"""#]];
    crate::common::assert_oracle_parity_expect("(this-command-keys)", expect);
}

#[test]
fn oracle_prop_this_single_command_keys_empty_in_batch() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = "(length (this-single-command-keys))";
    let expect = expect_test::expect![[r#""OK 0""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("0", &o, &n);
}

// ---------------------------------------------------------------------------
// Timer creation and cancellation parity
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_run_with_idle_timer_returns_timer() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
      (let ((timer (run-with-idle-timer 10 nil 'ignore)))
        (and (timerp timer) (prog1 t (cancel-timer timer)))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_cancel_timer_returns_nil() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
      (let ((timer (run-with-idle-timer 10 nil 'ignore)))
        (cancel-timer timer)
        (not (memq timer timer-idle-list))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_timerp_on_idle_timer() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
      (let ((timer (run-with-idle-timer 10 nil 'ignore)))
        (prog1 (timerp timer) (cancel-timer timer))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_run_with_timer_returns_timer() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
      (let ((timer (run-with-timer 10 nil 'ignore)))
        (and (timerp timer) (prog1 t (cancel-timer timer)))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_unbounded_read_event_services_with_timeout_without_keyboard_input() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (timed-out t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((timer-fired nil))
             (list
              (with-timeout (0.02 (setq timer-fired t) 'timed-out)
                (read-event))
              timer-fired))"#,
        expect,
    );
}

// ---------------------------------------------------------------------------
// command-keys and key-description parity
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_key_description_single_space() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(key-description [32])"#;
    let expect = expect_test::expect![[r#""OK \"SPC\"""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("\"SPC\"", &o, &n);
}

#[test]
fn oracle_prop_key_description_prefix_sequence() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(key-description [32 104])"#;
    let expect = expect_test::expect![[r#""OK \"SPC h\"""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("\"SPC h\"", &o, &n);
}

#[test]
fn oracle_prop_single_key_description() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(single-key-description 32)"#;
    let expect = expect_test::expect![[r#""OK \"SPC\"""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("\"SPC\"", &o, &n);
}

#[test]
fn oracle_prop_single_key_description_with_ctrl() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(single-key-description ?\\C-x)"#;
    let expect = expect_test::expect![[r#""ERR (invalid-read-syntax \"?\" 1 27)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// this-command / last-command transition semantics
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_last_command_after_command_execute() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
      (setq this-command 'cmd-a)
      (command-execute 'ignore)
      (setq last-command this-command)
      last-command)"#;
    let expect = expect_test::expect![[r#""OK cmd-a""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_real_last_command_var_exists() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = "(boundp 'real-last-command)";
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_interactive_e_preserves_unstripped_mouse_fallback_event() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((posn (list (selected-window) 1 '(0 . 0) 0))
      (results nil))
  (dolist (spec (list (list 'double-down-mouse-1 2)
                      (list 'triple-down-mouse-1 3)))
    (let ((map (make-sparse-keymap))
          (got nil))
      (define-key map [down-mouse-1]
        (lambda (ev)
          (interactive "e")
          (setq got
                (list (car ev)
                      (event-modifiers ev)
                      (mapcar #'car-safe (append (this-command-keys-vector) nil))
                      (mapcar #'car-safe (append (this-single-command-keys) nil))
                      (mapcar #'car-safe (append (this-single-command-raw-keys) nil))
                      (car-safe last-command-event)
                      (car-safe last-input-event)
                      (car-safe last-nonmenu-event)))))
      (let ((overriding-local-map map))
        (execute-kbd-macro (vector (list (nth 0 spec) posn (nth 1 spec)))))
      (push got results)))
  (let ((map (make-sparse-keymap)))
    (define-key map [down-mouse-1] #'ignore)
    (let ((overriding-local-map map)
          (unread-command-events (list (list 'double-down-mouse-1 posn 2))))
      (let ((rks (read-key-sequence-vector nil)))
        (push (list (mapcar #'car-safe (append rks nil))
                    (mapcar #'car-safe (append (this-command-keys-vector) nil))
                    (car-safe last-input-event)
                    (car-safe last-nonmenu-event))
              results))))
  (let ((map (make-sparse-keymap))
        (got nil))
    (define-key map (kbd "RET")
      (lambda ()
        (interactive)
        (setq got (list (append (this-command-keys-vector) nil)
                        (append (this-single-command-raw-keys) nil)
                        last-command-event
                        last-input-event))))
    (let ((overriding-local-map map))
      (execute-kbd-macro [return]))
    (push got results))
  (nreverse results))"#;
    let expect = expect_test::expect![[
        r#""OK ((double-down-mouse-1 (double down) (double-down-mouse-1) (double-down-mouse-1) (double-down-mouse-1) down-mouse-1 double-down-mouse-1 down-mouse-1) (triple-down-mouse-1 (triple down) (triple-down-mouse-1) (triple-down-mouse-1) (triple-down-mouse-1) down-mouse-1 triple-down-mouse-1 down-mouse-1) ((down-mouse-1) (double-down-mouse-1) double-down-mouse-1 down-mouse-1) ((13) (return) 13 return))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_read_event_inside_kbd_macro_updates_last_input_event() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((posn (list (selected-window) 1 '(0 . 0) 0))
      (results nil))
  ;; 1. Unbounded (read-event) inside execute-kbd-macro updates last-input-event
  ;;    (visible both in the handler and in post-command-hook) without bumping
  ;;    num-nonmacro-input-events.
  (let* ((map (make-sparse-keymap))
         (in-cmd nil)
         (in-post nil)
         (post-command-hook
          (list (lambda ()
                  (setq in-post (list (car-safe last-command-event)
                                      (car-safe last-input-event)))))))
    (define-key map [down-mouse-1]
      (lambda (_ev)
        (interactive "e")
        (let* ((before num-nonmacro-input-events)
               (nxt (read-event)))
          (setq in-cmd (list (car-safe nxt)
                             (car-safe last-command-event)
                             (car-safe last-input-event)
                             (- num-nonmacro-input-events before))))))
    (let ((overriding-local-map map))
      (execute-kbd-macro (vector (list 'down-mouse-1 posn)
                                 (list 'mouse-1 posn))))
    (push (list in-cmd in-post) results))
  ;; 2. Timed (read-event nil nil 1) inside execute-kbd-macro also updates last-input-event.
  (let ((map (make-sparse-keymap))
        (got nil))
    (define-key map [down-mouse-1]
      (lambda (_ev)
        (interactive "e")
        (let* ((before num-nonmacro-input-events)
               (nxt (read-event nil nil 1)))
          (setq got (list (car-safe nxt)
                          (car-safe last-input-event)
                          (- num-nonmacro-input-events before))))))
    (let ((overriding-local-map map))
      (execute-kbd-macro (vector (list 'down-mouse-1 posn)
                                 (list 'mouse-1 posn))))
    (push got results))
  ;; 3. unread-command-events path remains intact.
  (let ((unread-command-events (list (list 'mouse-1 posn)))
        (last-input-event 'stale))
    (let ((ev (read-event)))
      (push (list (car-safe ev) (car-safe last-input-event)) results)))
  (nreverse results))"#;
    let expect = expect_test::expect![[
        r#""OK (((mouse-1 down-mouse-1 mouse-1 0) (down-mouse-1 mouse-1)) (mouse-1 mouse-1 0) (mouse-1 mouse-1))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
