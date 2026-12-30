//! Oracle parity tests for the three lists of keys that a command can ask for:
//! `this-command-keys-vector` (the whole command), `this-single-command-keys`
//! (its last key sequence) and `this-single-command-raw-keys` (what
//! `read_key_sequence` itself read, before translation). GNU keeps them in
//! `this_command_keys`, `this_single_command_key_start` and `raw_keybuf`
//! (src/keyboard.c), and each has its own rule for when it starts over.

use crate::common::assert_oracle_parity_expect;

/// `(ck-run KEYS)` runs KEYS as a keyboard macro and gives what `(ck TAG)`
/// noted on the way: TAG and the three lists. `(ck-key KEYS BODY...)` binds
/// KEYS to a command.
const CK: &str = r#"(defvar ck-log nil)
  (defun ck (tag)
    (push (list tag
                (append (this-command-keys-vector) nil)
                (append (this-single-command-keys) nil)
                (append (this-single-command-raw-keys) nil))
          ck-log))
  (defun ck-heads (keys) (mapcar (lambda (key) (if (consp key) (car key) key)) keys))
  (defun ck-taken ()
    (prog1 (mapcar (lambda (note) (cons (car note) (mapcar #'ck-heads (cdr note))))
                   (nreverse ck-log))
      (setq ck-log nil)))
  (defmacro ck-key (keys &rest body)
    `(global-set-key (kbd ,keys) (lambda () (interactive) ,@body)))
  (defun ck-run (keys)
    (execute-kbd-macro (if (stringp keys) (kbd keys) keys))
    (ck-taken))
  (ck-key "C-c a" (ck 'command))"#;

fn with_ck(body: &str) -> String {
    format!("(progn {CK} {body})")
}

fn assert_keys(body: &str, expected: expect_test::Expect) {
    assert_oracle_parity_expect(&with_ck(body), expected);
}

#[test]
fn oracle_command_key_records_a_plain_command_and_a_prefix_argument() {
    assert_keys(
        r#"(list (ck-run "C-c a") (ck-run "C-u C-c a") (ck-run "C-u 1 2 C-c a")
                 (ck-run "M-3 C-c a") (ck-run "C-c a C-c a") (progn (ck 'end) (ck-taken)))"#,
        expect_test::expect![[
            r#""OK (((command (3 97) (3 97) (3 97))) ((command (3 97) (3 97) (3 97))) ((command (3 97) (3 97) (3 97))) ((command (3 97) (3 97) (3 97))) ((command (3 97) (3 97) (3 97)) (command (3 97) (3 97) (3 97))) ((end nil nil nil)))""#
        ]],
    );
}

/// `read_char` adds a command key, and only `read_key_sequence` adds raw keys.
#[test]
fn oracle_command_key_records_an_event_read_by_the_command_is_no_raw_key() {
    assert_keys(
        r#"(progn
             (ck-key "C-c b" (ck 'before) (read-event) (ck 'event))
             (ck-key "C-c c" (read-char) (ck 'char))
             (ck-key "C-c d" (read-char-exclusive) (ck 'exclusive))
             (ck-key "C-c e" (read-event nil nil 0.01) (ck 'timed))
             (list (ck-run "C-c b z") (ck-run "C-c c z") (ck-run "C-c d z")
                   (ck-run "C-c e z") (ck-run "C-u C-c b z")))"#,
        expect_test::expect![[
            r#""OK (((before (3 98) (3 98) (3 98)) (event (3 98 122) (3 98 122) (3 98))) ((char (3 99 122) (3 99 122) (3 99))) ((exclusive (3 100 122) (3 100 122) (3 100))) ((timed (3 101) (3 101) (3 101))) ((before (3 98) (3 98) (3 98)) (event (3 98 122) (3 98 122) (3 98))))""#
        ]],
    );
}

/// CONTINUE-ECHO keeps the command keys, but the single sequence is the new one.
#[test]
fn oracle_command_key_records_a_key_sequence_read_by_the_command() {
    assert_keys(
        r#"(progn
             (ck-key "C-c b" (read-key-sequence nil) (ck 'fresh))
             (ck-key "C-c c" (read-key-sequence nil t) (ck 'continued))
             (ck-key "C-c d" (read-key-sequence-vector nil t) (read-event) (ck 'then-event))
             (ck-key "C-c e" (read-key) (ck 'read-key))
             (list (ck-run "C-c b C-c a") (ck-run "C-c c C-c a") (ck-run "C-u C-c c C-c a")
                   (ck-run "C-c d C-c a z") (ck-run "C-c e z")))"#,
        expect_test::expect![[
            r#""OK (((fresh (3 97) (3 97) (3 97))) ((continued (3 99 3 97) (3 97) (3 97))) ((continued (3 99 3 97) (3 97) (3 97))) ((then-event (3 100 3 97 122) (3 97 122) (3 97))) ((read-key (122) (122) (122))))""#
        ]],
    );
}

/// Neither function touches the raw keys. Clearing also leaves the place where the
/// single sequence starts, so a key read afterwards may be before it.
#[test]
fn oracle_command_key_records_clearing_and_setting_the_command_keys() {
    assert_keys(
        r#"(progn
             (ck-key "C-c b" (clear-this-command-keys t) (ck 'cleared))
             (ck-key "C-c c" (set--this-command-keys "xy") (ck 'set))
             (ck-key "C-c d" (read-key-sequence nil t) (clear-this-command-keys t)
                     (read-event) (ck 'one-key) (read-event) (read-event) (ck 'three-keys))
             (list (ck-run "C-c b") (ck-run "C-u C-c c") (ck-run "C-c d C-c a x y z")))"#,
        expect_test::expect![[
            r#""OK (((cleared nil nil (3 98))) ((set (120 121) (120 121) (3 99))) ((one-key (120) nil (3 97)) (three-keys (120 121 122) (122) (3 97))))""#
        ]],
    );
}

#[test]
fn oracle_command_key_records_a_macro_run_by_a_command_leaves_no_keys() {
    assert_keys(
        r#"(progn
             (ck-key "C-c b" (execute-kbd-macro (kbd "C-c a")) (ck 'after))
             (list (ck-run "C-c b") (ck-run "C-u C-c b")))"#,
        expect_test::expect![[
            r#""OK (((command (3 97) (3 97) (3 97)) (after nil nil nil)) ((command (3 97) (3 97) (3 97)) (after nil nil nil)))""#
        ]],
    );
}

#[test]
fn oracle_command_key_records_a_minibuffer_gives_back_the_command_keys_but_not_the_raw_keys() {
    assert_keys(
        r#"(progn
             (ck-key "C-c b" (read-string "x") (ck 'after))
             (ck-key "C-c c" (read-key-sequence nil t) (read-string "x") (ck 'after-continued))
             (list (ck-run "C-c b u v RET") (ck-run "C-u C-c b u RET")
                   (ck-run "C-c c C-c a u RET")))"#,
        expect_test::expect![[
            r#""OK (((after (3 98) (3 98) (13))) ((after (3 98) (3 98) (13))) ((after-continued (3 99 3 97) (3 99 3 97) (13))))""#
        ]],
    );
}

/// Even if it shows no menu.
#[test]
fn oracle_command_key_records_x_popup_menu_starts_the_raw_keys_over() {
    assert_keys(
        r#"(progn
             (ck-key "C-c b" (x-popup-menu nil '(keymap "x")) (ck 'after))
             (ck-run "C-c b"))"#,
        expect_test::expect![[r#""OK ((after (3 98) (3 98) nil))""#]],
    );
}

#[test]
fn oracle_command_key_records_an_event_read_again_is_a_command_key_only_if_there_is_none() {
    assert_keys(
        r#"(progn
             (ck-key "C-c b" (let ((unread-command-events (list ?z ?\C-c ?a)))
                               (read-event) (ck 'event)
                               (read-key-sequence nil) (ck 'sequence)))
             (list (ck-run "C-c b")
                   (let ((unread-command-events (list ?\C-c ?a)))
                     (read-key-sequence nil) (ck 'sequence) (ck-taken))
                   (let ((unread-command-events (list ?x)))
                     (read-event) (ck 'event) (ck-taken))))"#,
        expect_test::expect![[
            r#""OK (((event (3 98) (3 98) (3 98)) (sequence (3) (3) (3 97))) ((sequence (3) (3) (3 97))) ((event (3) (3) (3 97))))""#
        ]],
    );
}

#[test]
fn oracle_command_key_records_translated_keys_are_command_keys_and_the_typed_ones_raw_keys() {
    assert_keys(
        r#"(progn
             (define-key key-translation-map (kbd "C-c q") (kbd "C-c a"))
             (ck-key "<f5>" (ck 'f5))
             (list (ck-run "C-c q") (ck-run "C-u C-c q") (ck-run "<S-f5>")))"#,
        expect_test::expect![[
            r#""OK (((command (3 97) (3 97) (3 113))) ((command (3 97) (3 97) (3 113))) ((f5 (f5) (f5) (S-f5))))""#
        ]],
    );
}

/// The function's events are command keys while it runs, and the translation
/// replaces them. What it puts back is read again.
#[test]
fn oracle_command_key_records_events_that_a_translation_function_reads() {
    assert_keys(
        r#"(progn
             (define-key input-decode-map (kbd "C-c r")
               (lambda (_) (ck 'called) (read-event) (ck 'read) (kbd "C-c a")))
             (define-key input-decode-map (kbd "C-c s")
               (lambda (_) (read-event)
                 (setq unread-command-events (append (list ?a) unread-command-events))
                 [?\C-c]))
             (define-key input-decode-map (kbd "C-c t")
               (lambda (_) (read-event)
                 (setq unread-command-events (append (list ?\C-c ?a) unread-command-events))
                 []))
             (define-key input-decode-map (kbd "C-c u")
               (lambda (_) (read-key-sequence nil) (kbd "C-c a")))
             (list (ck-run "C-c r z") (ck-run "C-c s z") (ck-run "C-c t z")
                   (ck-run "C-c u z") (ck-run "C-u C-c r z")))"#,
        expect_test::expect![[
            r#""OK (((called (3 114) (3 114) (3 114)) (read (3 114 122) (3 114 122) (3 114)) (command (3 97) (3 97) (3 114))) ((command (3) (3) (3 115 97))) ((command (3) (3) (3 116 3 97))) ((command (3 97) (3 97) (122))) ((called (3 114) (3 114) (3 114)) (read (3 114 122) (3 114 122) (3 114)) (command (3 97) (3 97) (3 114))))""#
        ]],
    );
}

#[test]
fn oracle_command_key_records_an_undefined_mouse_event_stays_a_raw_key() {
    assert_keys(
        r#"(let* ((posn (list (selected-window) 1 '(0 . 0) 0))
                  (down (list 'down-mouse-9 posn)))
             (global-set-key [mouse-9] (lambda () (interactive "@") (ck 'click)))
             (list (ck-run (vector down ?\C-c ?a))
                   (ck-run (vector ?\C-u down ?\C-c ?a))
                   (ck-run (vector ?\C-c down ?a))
                   (ck-run (vector down (list 'mouse-9 posn)))
                   (ck-run (vector (list 'double-mouse-9 posn 2)))))"#,
        expect_test::expect![[
            r#""OK (((command (3 97) (3 97) (down-mouse-9 3 97))) ((command (3 97) (3 97) (down-mouse-9 3 97))) ((command (3 97) (3 97) (3 down-mouse-9 97))) ((click (mouse-9) (mouse-9) (down-mouse-9 mouse-9))) ((click (double-mouse-9) (double-mouse-9) (double-mouse-9))))""#
        ]],
    );
}

#[test]
fn oracle_command_key_records_a_deferred_switch_frame_event_is_no_key() {
    assert_keys(
        r#"(ck-run (vector ?\C-c (list 'switch-frame (selected-frame)) ?a))"#,
        expect_test::expect![[r#""OK ((command (3 97) (3 97) (3 97)))""#]],
    );
}

/// "Copy the event, in case it gets modified by side-effect by some remapping
/// function (bug#30955)."
#[test]
fn oracle_command_key_records_the_raw_event_is_a_copy() {
    assert_keys(
        r#"(let (found)
             (global-set-key [mouse-9]
               (lambda (event) (interactive "e")
                 (let ((raw (aref (this-single-command-raw-keys) 0)))
                   (setq found
                         (list (equal event raw) (eq event raw) (eq (cadr event) (cadr raw))
                               (eq event (aref (this-command-keys-vector) 0)))))))
             (execute-kbd-macro
              (vector (list 'mouse-9 (list (selected-window) 1 '(0 . 0) 0))))
             found)"#,
        expect_test::expect![[r#""OK (t nil t t)""#]],
    );
}

#[test]
fn oracle_command_key_records_a_macro_that_ends_inside_a_sequence() {
    assert_keys(
        r#"(progn
             (ck-key "C-c b" (execute-kbd-macro (kbd "C-c")) (ck 'after))
             (ck-key "C-c c" (read-key-sequence nil) (ck 'unfinished))
             (list (ck-run "C-c") (progn (ck 'end) (ck-taken))
                   (ck-run "C-c b") (ck-run "C-c c C-x")))"#,
        expect_test::expect![[
            r#""OK (nil ((end (3) (3) (3))) ((after (3) (3) (3))) ((unfinished (24) (24) (24))))""#
        ]],
    );
}

#[test]
fn oracle_command_key_records_an_input_method_sees_no_keys() {
    assert_keys(
        r#"(progn
             (global-set-key "q" (lambda () (interactive) (ck 'command)))
             (let ((input-method-function
                    (lambda (key) (ck 'method)
                      (if (eq key ?p) (progn (read-event) (ck 'method-read) (list ?q)) (list key)))))
               (list (ck-run "q") (ck-run "p z") (ck-run "C-u p z"))))"#,
        expect_test::expect![[
            r#""OK (((method nil nil nil) (command (113) (113) (113))) ((method nil nil nil) (method-read (122) (122) nil) (command (113) (113) (113))) ((method nil nil nil) (method-read (122) (122) nil) (command (113) (113) (113))))""#
        ]],
    );
}

/// GNU `read_char` reads an event of `unread-command-events` again if it finds
/// it before it waits. `kbd_buffer_get_event` returns one that a timer adds
/// during the wait like a typed key.
#[test]
fn oracle_command_key_records_an_event_that_arrives_during_the_wait_is_a_fresh_key() {
    assert_keys(
        r#"(let ((later (lambda (event)
                            (run-at-time 0.05 nil
                              (lambda () (setq unread-command-events (list event)))))))
             (list (progn (set--this-command-keys "xy") (funcall later ?a)
                          (read-event) (ck 'event) (ck-taken))
                   (progn (set--this-command-keys "xy") (funcall later ?a)
                          (read-key-sequence nil t) (ck 'sequence) (ck-taken))
                   (progn (set--this-command-keys "xy")
                          (setq unread-command-events (list ?a))
                          (read-key-sequence nil t) (ck 'again) (ck-taken))))"#,
        expect_test::expect![[
            r#""OK (((event (120 121 97) (120 121 97) nil)) ((sequence (120 121 97) (97) (97))) ((again (120 121) (121) (97))))""#
        ]],
    );
}

/// GNU `read_key_sequence` assigns `last-nonmenu-event` before invoking
/// `input-decode-map`, `local-function-key-map`, and `key-translation-map`,
/// and replays it after each applied translation (`src/keyboard.c:11668-11767`).
#[test]
fn oracle_command_key_records_last_nonmenu_event_during_translation_maps() {
    assert_oracle_parity_expect(
        r#"(let ((log nil))
             (let ((input-decode-map (make-sparse-keymap))
                   (local-function-key-map (make-sparse-keymap))
                   (key-translation-map (make-sparse-keymap)))
               (define-key input-decode-map "a"
                 (lambda (_p)
                   (push (list 'in-decode last-nonmenu-event last-input-event) log)
                   "b"))
               (define-key key-translation-map "b"
                 (lambda (_p)
                   (push (list 'in-key-trans last-nonmenu-event last-input-event) log)
                   "c"))
               (define-key local-function-key-map [f9]
                 (lambda (_p)
                   (push (list 'in-fn-key last-nonmenu-event last-input-event) log)
                   "x"))
               (let ((unread-command-events (list ?a)))
                 (push (list 'after-a (read-key-sequence nil) last-nonmenu-event) log))
               (let ((unread-command-events (list 'f9)))
                 (push (list 'after-f9 (read-key-sequence nil) last-nonmenu-event) log)))
             (nreverse log))"#,
        expect_test::expect![[
            r#""OK ((in-decode 97 97) (in-key-trans 98 97) (after-a \"c\" 99) (in-fn-key f9 f9) (after-f9 \"x\" 120))""#
        ]],
    );
}

/// Dropping an event to `[]` in `input-decode-map` sees that event in
/// `last-nonmenu-event` during the decode function and updates it for the
/// subsequent event.
#[test]
fn oracle_command_key_records_last_nonmenu_event_across_empty_decode_translation() {
    assert_oracle_parity_expect(
        r#"(let ((log nil)
                 (input-decode-map (make-sparse-keymap)))
             (define-key input-decode-map "a"
               (lambda (_p)
                 (push (list 'drop-a last-nonmenu-event) log)
                 []))
             (define-key input-decode-map "b"
               (lambda (_p)
                 (push (list 'see-b last-nonmenu-event) log)
                 "b"))
             (let ((unread-command-events (list ?\C-x ?a ?b)))
               (push (list 'after (read-key-sequence-vector nil) last-nonmenu-event) log))
             (let ((unread-command-events (list ?a ?b)))
               (push (list 'after-empty (read-key-sequence nil) last-nonmenu-event) log))
             (nreverse log))"#,
        expect_test::expect![[
            r#""OK ((drop-a 97) (see-b 98) (after [24 98] 98) (drop-a 97) (see-b 98) (after-empty \"b\" 98))""#
        ]],
    );
}

/// A mouse click expands its imaginary area prefix (`mode-line`) before
/// `input-decode-map` runs, while a menu tail `(EVENT . disabled)` leaves
/// `last-nonmenu-event` on the preceding non-menu key.
#[test]
fn oracle_command_key_records_mouse_area_in_input_decode_and_menu_provenance() {
    assert_oracle_parity_expect(
        r#"(progn
             (put 'mouse-1 'event-kind 'mouse-click)
             (let ((log nil)
                   (input-decode-map (make-sparse-keymap)))
               (define-key input-decode-map [mode-line mouse-1]
                 (lambda (_p)
                   (push (list 'mode-line-decode (car-safe last-nonmenu-event)) log)
                   "M"))
               (let ((unread-command-events
                      (list (list 'mouse-1 (list (selected-window) 'mode-line (cons 1 1) 0)))))
                 (push (list 'after-click (read-key-sequence-vector nil) last-nonmenu-event) log))
               (let ((unread-command-events (list ?\C-c (cons 'choose 'disabled))))
                 (push (list 'after-menu (read-key-sequence-vector nil) last-nonmenu-event) log))
               (nreverse log)))"#,
        expect_test::expect![[
            r#""OK ((mode-line-decode mouse-1) (after-click [77] 77) (after-menu [3 choose] 3))""#
        ]],
    );
}
