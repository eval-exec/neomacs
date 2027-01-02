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

use crate::common::{assert_ok_eq, assert_oracle_parity, eval_oracle_and_neovm};

// ---------------------------------------------------------------------------
// this-command initial state
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_this_command_initially_nil() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(null this-command)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_real_this_command_initially_nil() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(null real-this-command)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_this_original_command_initially_nil() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) =
        crate::common::eval_oracle_and_neovm_expect("(null this-original-command)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_last_command_initially_nil() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(null last-command)", expect);
    assert_ok_eq("t", &o, &n);
}

// ---------------------------------------------------------------------------
// echo-keystrokes-help default
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_echo_keystrokes_help_default() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) =
        crate::common::eval_oracle_and_neovm_expect("(symbol-value 'echo-keystrokes-help)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_echo_keystrokes_default_value() {
    let expect = expect_test::expect![[r#""OK 1""#]];
    crate::common::assert_oracle_parity_expect("(default-value 'echo-keystrokes)", expect);
}

// ---------------------------------------------------------------------------
// this-command set by command-execute
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_this_command_after_call_interactively() {
    let form = r#"(progn
      (call-interactively (setq this-command 'ignore))
      this-command)"#;
    let expect = expect_test::expect![[r#""OK ignore""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_this_command_set_by_setq() {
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
    let expect = expect_test::expect![[r#""OK 0""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(minibuffer-depth)", expect);
    assert_ok_eq("0", &o, &n);
}

#[test]
fn oracle_prop_minibufferp_initially_nil() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(minibufferp)", expect);
    assert_ok_eq("nil", &o, &n);
}

#[test]
fn oracle_prop_active_minibuffer_window_initial() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(active-minibuffer-window)", expect);
    assert_ok_eq("nil", &o, &n);
}

#[test]
fn oracle_prop_minibuffer_exit_hook_bound() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) =
        crate::common::eval_oracle_and_neovm_expect("(boundp 'minibuffer-exit-hook)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_minibuffer_exit_hook_is_list() {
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
    let form = r#"(progn
      (let ((this-command nil))
        (command-execute 'ignore)
        this-command))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_this_command_keys_initially_empty() {
    let form = r#"(progn
      (let ((keys (this-command-keys)))
        (length keys)))"#;
    let expect = expect_test::expect![[r#""OK 0""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("0", &o, &n);
}

#[test]
fn oracle_unread_select_window_event_is_one_key_sequence_event() {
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

#[test]
fn oracle_multibyte_keymap_strings_do_not_bind_meta_chords() {
    let expect = expect_test::expect![[
        r#""OK ((t ignore ignore recenter nil 1) (ignore forward-word forward-word eval-expression) (4 4 \"one two three\") (ignore backward-word backward-word backward-word))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r#"(let* ((base (get-buffer-create "oracle-multibyte-host"))
                  (child (make-indirect-buffer base "oracle-multibyte-child"))
                  (parent (make-keymap))
                  (local (make-sparse-keymap))
                  (glyph (string 230))
                  (legacy (unibyte-string 230))
                  (byte8 (string-as-multibyte legacy))
                  (meta [?\M-f])
                  (escape [27 ?f]))
             (define-key parent glyph 'ignore)
             (define-key parent [186] 'ignore)
             (define-key parent byte8 'recenter)
             (set-keymap-parent local parent)
             (switch-to-buffer child)
             (insert "one two three")
             (use-local-map local)
             (let ((lookup (list (multibyte-string-p glyph)
                                 (lookup-key parent [230])
                                 (lookup-key parent (string 186))
                                 (lookup-key parent (vector (aref byte8 0)))
                                 (lookup-key parent meta)
                                 (lookup-key parent escape)))
                   (bindings (list (key-binding glyph)
                                   (key-binding meta)
                                   (key-binding escape)
                                   (key-binding [?\M-:]))))
               (goto-char (point-min))
               (execute-kbd-macro meta)
               (let ((meta-point (point)))
                 (goto-char (point-min))
                 (execute-kbd-macro escape)
                 (define-key parent legacy 'backward-word)
                 (list lookup bindings (list meta-point (point) (buffer-string))
                       (list (lookup-key parent glyph)
                             (lookup-key parent legacy)
                             (lookup-key parent escape)
                             (key-binding legacy))))))"#,
        expect,
    );
}

#[test]
fn oracle_local_escape_command_shadows_global_meta_prefix() {
    let expect = expect_test::expect![[
        r#""OK ((nil nil 1) (2 \"fone two three\") (forward-word forward-word backward-word) (self-insert-command nil))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r#"(let* ((base (get-buffer-create "oracle-escape-base"))
                  (child (make-indirect-buffer base "oracle-escape-child"))
                  (local (make-sparse-keymap))
                  (meta [?\M-f])
                  (escape [27 ?f]))
             (switch-to-buffer child)
             (insert "one two three")
             (use-local-map local)
             (define-key local [27] 'ignore)
             (let ((blocked (list (key-binding meta)
                                  (key-binding escape)
                                  (lookup-key (current-active-maps t) escape))))
               (goto-char (point-min))
               (execute-kbd-macro escape)
               (let ((escape-result (list (point) (buffer-string))))
                 (define-key local [27] nil)
                 (define-key local [27 ?z] 'backward-word)
                 (let ((merged (list (key-binding meta)
                                     (key-binding escape)
                                     (key-binding [?\M-z])))
                       (default-map (make-sparse-keymap)))
                   (define-key default-map [t] 'self-insert-command)
                   (use-local-map default-map)
                   (list blocked escape-result merged
                         (list (key-binding meta t)
                               (key-binding escape t)))))))"#,
        expect,
    );
}

#[test]
fn oracle_meta_prefix_filter_can_enable_positioned_symbols() {
    let expect = expect_test::expect![[r#""OK (ignore t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((symbols-with-pos-enabled nil)
                 (map (make-sparse-keymap))
                 (prefix (make-sparse-keymap)))
             (define-key prefix [?f] 'ignore)
             (fset 'oracle-positioned-meta-prefix prefix)
             (define-key map [27]
               '(menu-item "prefix" nil :filter
                  (lambda (_)
                    (setq symbols-with-pos-enabled t)
                    (position-symbol 'oracle-positioned-meta-prefix 7))))
             (list (lookup-key map [?\M-f]) symbols-with-pos-enabled))"#,
        expect,
    );
}

#[test]
fn oracle_execute_kbd_macro_publishes_raw_event_before_menu_filter() {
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
    let form = "(vectorp (this-single-command-keys))";
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_this_command_keys_type_in_batch() {
    let expect = expect_test::expect![[r#""OK \"\"""#]];
    crate::common::assert_oracle_parity_expect("(this-command-keys)", expect);
}

#[test]
fn oracle_prop_this_single_command_keys_empty_in_batch() {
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
    let form = r#"(progn
      (let ((timer (run-with-idle-timer 10 nil 'ignore)))
        (and (timerp timer) (prog1 t (cancel-timer timer)))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_cancel_timer_returns_nil() {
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
    let form = r#"(progn
      (let ((timer (run-with-idle-timer 10 nil 'ignore)))
        (prog1 (timerp timer) (cancel-timer timer))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_run_with_timer_returns_timer() {
    let form = r#"(progn
      (let ((timer (run-with-timer 10 nil 'ignore)))
        (and (timerp timer) (prog1 t (cancel-timer timer)))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_unbounded_read_event_services_with_timeout_without_keyboard_input() {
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
    let form = r#"(key-description [32])"#;
    let expect = expect_test::expect![[r#""OK \"SPC\"""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("\"SPC\"", &o, &n);
}

#[test]
fn oracle_prop_key_description_prefix_sequence() {
    let form = r#"(key-description [32 104])"#;
    let expect = expect_test::expect![[r#""OK \"SPC h\"""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("\"SPC h\"", &o, &n);
}

#[test]
fn oracle_prop_single_key_description() {
    let form = r#"(single-key-description 32)"#;
    let expect = expect_test::expect![[r#""OK \"SPC\"""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("\"SPC\"", &o, &n);
}

#[test]
fn oracle_prop_single_key_description_with_ctrl() {
    let form = r#"(single-key-description ?\\C-x)"#;
    let expect = expect_test::expect![[r#""ERR (invalid-read-syntax \"?\" 1 27)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// this-command / last-command transition semantics
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_last_command_after_command_execute() {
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
    let form = "(boundp 'real-last-command)";
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_interactive_e_preserves_unstripped_mouse_fallback_event() {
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

#[test]
fn oracle_execute_kbd_macro_decodes_latin1_meta_and_preserves_raw_bytes() {
    let form = r#"(with-temp-buffer
  (save-window-excursion
    (set-window-buffer (selected-window) (current-buffer))
    (let* ((raw-byte (string-as-multibyte (unibyte-string 230)))
           (map (make-sparse-keymap)))
      (define-key map (vector (aref raw-byte 0)) 'end-of-line)
      (use-local-map map)
      (mapcar
       (lambda (macro)
         (erase-buffer)
         (insert "one two three")
         (goto-char (point-min))
         (execute-kbd-macro macro)
         (list (point) (buffer-string)))
       (list (string 230)
             (unibyte-string 230)
             raw-byte
             [230]
             (string #x100))))))"#;
    let expect = expect_test::expect![[
        r#""OK ((4 \"one two three\") (4 \"one two three\") (14 \"one two three\") (2 \"æone two three\") (2 \"Āone two three\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_key_description_multibyte_flag_matches_gnu() {
    let form = r#"(list
  (mapcar (lambda (spec) (multibyte-string-p (key-description (kbd spec))))
          (list "C-x C-f" "M-x" "C-M-a" "TAB" "<tab>" "RET" "C-c a b" "" "<f1>" "C-<left>"))
  (mapcar (lambda (ev) (multibyte-string-p (single-key-description ev)))
          (list ?a ?\t ?\r 'tab 'return 'f1)))"#;
    let expect =
        expect_test::expect![[r#""OK ((t t t t nil t t nil nil nil) (t t t nil nil nil))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_text_char_description_shapes_match_gnu() {
    let form = r#"(let ((c 28) (r 4194176))
  (list (append (text-char-description c) nil)
        (multibyte-string-p (text-char-description c))
        (append (text-char-description r) nil)
        (multibyte-string-p (text-char-description r))))"#;
    let expect = expect_test::expect![[r#""OK ((94 92) nil (4194176) t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

/// A timer that runs a nested `read-key-sequence' while the command loop is
/// blocked in `read_char' must not leave its events in the outer reader.
/// GNU `read_key_sequence' keeps `keybuf'/`t' on the C stack
/// (`src/keyboard.c:10898-10970`, first-event `active_maps' rebuild at
/// :11365-11380), so the next outer key starts a fresh sequence and resolves
/// in the selected window's buffer.
#[test]
fn oracle_nested_key_read_in_timer_does_not_leak_into_outer_key_sequence() {
    let form = r#"(progn
  (defvar oracle-nested-read-hit-count 0)
  (defvar oracle-nested-read-hit-buffers nil)
  (defvar oracle-nested-read-undefined-events nil)
  (setq oracle-nested-read-hit-count 0
        oracle-nested-read-hit-buffers nil
        oracle-nested-read-undefined-events nil)

  (let ((old-buf (get-buffer-create "*old-buf*"))
        (new-buf (get-buffer-create "*new-agent-shell*"))
        (new-map (make-sparse-keymap)))
    (define-key new-map (kbd "M-2")
      (lambda ()
        (interactive)
        (setq oracle-nested-read-hit-count
              (1+ oracle-nested-read-hit-count))
        (push (buffer-name (current-buffer))
              oracle-nested-read-hit-buffers)))
    (with-current-buffer new-buf
      (use-local-map new-map))
    (set-window-buffer (selected-window) old-buf)
    (set-buffer old-buf)

    (advice-add 'undefined :before
                (lambda (&rest _)
                  (push (list :keys (this-command-keys-vector)
                              :desc (key-description
                                     (this-single-command-keys)))
                        oracle-nested-read-undefined-events)))

    (run-at-time
     0.02 nil
     (lambda ()
       (save-current-buffer
         (setq unread-command-events
               (list ?\r (aref (kbd "M-2") 0) (aref (kbd "M-2") 0)))
         (read-key-sequence "Pick session: ")
         (select-window
          (display-buffer new-buf '(display-buffer-same-window))))
       (run-at-time 0.05 nil #'exit-recursive-edit)))

    (recursive-edit)
    (list oracle-nested-read-hit-count
          (nreverse oracle-nested-read-hit-buffers)
          (nreverse oracle-nested-read-undefined-events))))"#;
    let expect =
        expect_test::expect![[r#""OK (2 (\"*new-agent-shell*\" \"*new-agent-shell*\") nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

/// Command-key publication belongs to GNU's keyboard, not to one
/// `read_key_sequence` invocation. A nested `read-key-sequence' started from
/// a timer clears and republishes `this-command-keys`/`raw_keybuf`
/// (`src/keyboard.c:11382-11386`, `:11919-11923`, `:12249-12331`), and those
/// published keys remain visible after the nested reader returns.
#[test]
fn oracle_nested_key_read_preserves_gnu_command_key_publication() {
    let form = r#"(progn
  (setq unread-command-events nil)
  (let (inner inner-keys inner-raw inner-single)
    (run-at-time
     0.02 nil
     (lambda ()
       (setq unread-command-events (list ?a))
       (setq inner (read-key-sequence "inner: ")
             inner-keys (this-command-keys-vector)
             inner-raw (this-single-command-raw-keys)
             inner-single (this-single-command-keys))
       (run-at-time 0.02 nil #'exit-recursive-edit)))
    (recursive-edit)
    (list (append inner nil)
          (append inner-keys nil)
          (append inner-raw nil)
          (append inner-single nil)
          (append (this-command-keys-vector) nil)
          (append (this-single-command-raw-keys) nil)
          (append (this-single-command-keys) nil))))"#;
    let expect = expect_test::expect![[r#""OK ((97) (97) (97) (97) (97) (97) (97))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

/// A nested reader resets and republishes the keyboard-wide command keys; the
/// outer reader's next fresh event appends to that publication in GNU
/// (`read_char`'s `add_command_key` and `raw_keybuf` append), even though its
/// own `keybuf` accumulator was suspended and restored independently.
#[test]
fn oracle_nested_key_read_then_outer_command_publishes_gnu_keys() {
    let form = r#"(progn
  (setq unread-command-events nil)
  (let (after-inner outer-keys outer-raw
        (map (make-sparse-keymap)))
    (define-key map "b"
      (lambda ()
        (interactive)
        (setq outer-keys (append (this-command-keys-vector) nil)
              outer-raw (append (this-single-command-raw-keys) nil))
        (run-at-time 0.01 nil #'exit-recursive-edit)))
    (use-local-map map)
    (run-at-time
     0.02 nil
     (lambda ()
       (setq unread-command-events (list ?a))
       (read-key-sequence "inner: ")
       (setq after-inner
             (list :keys (append (this-command-keys-vector) nil)
                   :raw (append (this-single-command-raw-keys) nil)))
       (setq unread-command-events (list ?b))))
    (recursive-edit)
    (list after-inner outer-keys outer-raw)))"#;
    let expect = expect_test::expect![[r#""OK ((:keys (97) :raw (97)) (97 98) (97 98))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

/// GNU replay after a key-translation-map callback resets the published
/// command keys to the invocation's start and replays the translated keybuf
/// (`src/keyboard.c:11057-11058`, `:11183-11195`), even when the callback's
/// nested `read-key-sequence` published its own key and cleared the outer
/// publication. The raw publication remains what the nested reader left.
#[test]
fn oracle_translation_callback_nested_read_replays_command_keys_like_gnu() {
    let form = r#"(let ((map (make-sparse-keymap))
        (key-translation-map (make-sparse-keymap))
        (results nil))
  (dolist (continue '(nil t))
    (define-key map "x" (make-sparse-keymap))
    (define-key map "c" #'ignore)
    (use-local-map map)
    (let (nested-raw)
      (define-key key-translation-map "b"
        (lambda (_prompt)
          (setq unread-command-events (list ?a))
          (let ((r (read-key-sequence nil continue)))
            (setq nested-raw (this-single-command-raw-keys))
            [?\c])))
      (setq unread-command-events (list ?x ?b))
      (let ((r (read-key-sequence nil)))
        (push (list :continue continue
                    :returned (append r nil)
                    :keys (append (this-command-keys-vector) nil)
                    :raw (append (this-single-command-raw-keys) nil)
                    :nested-raw (append nested-raw nil))
              results))))
  (nreverse results))"#;
    let expect = expect_test::expect![[
        r#""OK ((:continue nil :returned (120 99) :keys (120 99) :raw (97) :nested-raw (97)) (:continue t :returned (120 99) :keys (120 99) :raw (97) :nested-raw (97)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

/// An applied key-translation-map entry replays published command keys even
/// when its replacement equals the un-translated event. GNU resets
/// `this_command_key_count` to the invocation start on replay, so a nested
/// read's key does not remain published.
#[test]
fn oracle_applied_unchanged_translation_replays_publication() {
    let form = r#"(let ((key-translation-map (make-sparse-keymap))
        (map (make-sparse-keymap)))
  (define-key map "b" #'ignore)
  (use-local-map map)
  (let (nested-raw)
    (define-key key-translation-map "b"
      (lambda (_prompt)
        (setq unread-command-events (list ?a))
        (read-key-sequence nil)
        (setq nested-raw (this-single-command-raw-keys))
        [?b]))
    (setq unread-command-events (list ?b))
    (let ((r (read-key-sequence nil)))
      (list (append r nil)
            (append (this-command-keys-vector) nil)
            (append (this-single-command-raw-keys) nil)
            (append nested-raw nil)))))"#;
    let expect = expect_test::expect![[r#""OK ((98) (98) (97) (97))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// read-char, read-event and read-char-exclusive: GNU `read_filtered_event`
// ---------------------------------------------------------------------------

/// A key such as RET comes from a graphical frame as the symbol `return`, and
/// the readers of characters take it for its `ascii-character`.
#[test]
fn oracle_read_char_takes_a_key_symbol_for_its_character() {
    crate::common::assert_oracle_parity_expect(
        r#"(mapcar (lambda (event)
                     (mapcar (lambda (reader)
                               (let ((unread-command-events (list event)))
                                 (funcall reader nil nil 1)))
                             '(read-char read-char-exclusive read-event)))
                   '(return M-return tab backspace escape kp-5 kp-enter))"#,
        expect_test::expect![[
            r#""OK ((13 13 return) (134217741 134217741 M-return) (9 9 tab) (127 127 backspace) (27 27 escape) (53 53 kp-5) (13 13 kp-enter))""#
        ]],
    );
}

#[test]
fn oracle_read_char_reports_or_skips_a_key_without_a_character() {
    crate::common::assert_oracle_parity_expect(
        r#"(list (let ((unread-command-events (list 'f5 ?a)))
                   (list (condition-case err (read-char) (error err)) unread-command-events))
                 (let ((unread-command-events (list 'f5 ?a ?b)))
                   (list (read-char-exclusive) unread-command-events))
                 (let ((unread-command-events (list 'return)))
                   (put 'return 'ascii-character nil)
                   (unwind-protect (condition-case err (read-char) (error err))
                     (put 'return 'ascii-character 13))))"#,
        expect_test::expect![[
            r#""OK (((error \"Non-character input-event\") (f5)) (97 (98)) (error \"Non-character input-event\"))""#
        ]],
    );
}

/// The result is a character where the modifiers allow it.
#[test]
fn oracle_read_char_resolves_the_modifiers_of_a_character() {
    crate::common::assert_oracle_parity_expect(
        r#"(mapcar (lambda (event)
                     (mapcar (lambda (reader)
                               (let ((unread-command-events (list event)))
                                 (funcall reader)))
                             '(read-char read-char-exclusive read-event)))
                   '(?\S-a ?\C-\s ?\C-% ?\M-x))"#,
        expect_test::expect![[
            r#""OK ((65 65 33554529) (0 0 67108896) (67108901 67108901 67108901) (134217848 134217848 134217848))""#
        ]],
    );
}

/// A frame switch waits until a character came, and the next `read-event`
/// returns it. Only the last switch is kept.
#[test]
fn oracle_read_char_puts_a_frame_switch_off() {
    crate::common::assert_oracle_parity_expect(
        r#"(mapcar (lambda (reader)
                     (let ((unread-command-events
                            (list '(switch-frame one) '(switch-frame two) ?a)))
                       (list (funcall reader) unread-command-events
                             (read-event nil nil 0.01) (read-event nil nil 0.01))))
                   '(read-char read-char-exclusive))"#,
        expect_test::expect![[
            r#""OK ((97 nil (switch-frame two) nil) (97 nil (switch-frame two) nil))""#
        ]],
    );
}

/// INHERIT-INPUT-METHOD passes the character to `input-method-function`.
#[test]
fn oracle_read_char_inherits_the_input_method_when_asked() {
    crate::common::assert_oracle_parity_expect(
        r#"(let ((input-method-function (lambda (key) (list (1+ key) ?z))))
             (mapcar (lambda (reader)
                       (let ((unread-input-method-events (list ?a)))
                         (list (funcall reader nil t 0.01) (funcall reader nil t 0.01))))
                     '(read-char read-char-exclusive read-event)))"#,
        expect_test::expect![[r#""OK ((98 122) (98 122) (98 122))""#]],
    );
}

/// The event comes from a timer, so SECONDS decides the result: an object that
/// is no number means no limit, and a number of zero or less means no wait.
#[test]
fn oracle_read_event_waits_for_seconds_of_any_number() {
    crate::common::assert_oracle_parity_expect(
        r#"(mapcar (lambda (seconds)
                     (let ((timer (run-at-time 0.1 nil
                                    (lambda () (setq unread-command-events (list ?a))))))
                       (unwind-protect (read-event nil nil seconds)
                         (cancel-timer timer)
                         (setq unread-command-events nil))))
                   (list 'no-number nil 1.0e+INF (expt 10 40)
                         0 -1 -1.0e+INF (- (expt 10 40))))"#,
        expect_test::expect![[r#""OK (97 97 97 97 nil nil nil nil)""#]],
    );
}

/// An input method that takes the key and gives no event back starts the read
/// over, but not its time.
#[test]
fn oracle_read_event_keeps_its_end_time_after_the_input_method() {
    crate::common::assert_oracle_parity_expect(
        r#"(let* ((keys nil)
                  (input-method-function
                   (lambda (key) (push key keys) (sleep-for 1) nil))
                  (unread-input-method-events (list ?a))
                  (start (float-time))
                  (event (read-event nil t 1)))
             (list event keys (< (- (float-time) start) 1.7)))"#,
        expect_test::expect![[r#""OK (nil (97) t)""#]],
    );
}
