//! Oracle parity for GNU `read_char`'s help character
//! (src/keyboard.c:3388-3420 at emacs-31.1,
//! a360712c9d272d950d8d8255ef74570f7e90b7d9).
//!
//! When `help-form` is non-nil and the event is `help-char` or in
//! `help-event-list`, `read_char` saves the window configuration, calls
//! `help-form-show` through its function cell, reads the next event in the
//! help character's place, and restores the configuration
//! (`read_char_help_form_unwind`, keyboard.c:2304-2311).  A space after the
//! help is dropped and one more event is read.

use crate::common::assert_oracle_parity_expect;

/// `(let ((orig ...)) (unwind-protect (progn (fset 'help-form-show
/// FUNCTION) BODY) (fset 'help-form-show orig)))`.
fn with_help_form_show(function: &str, body: &str) -> String {
    format!(
        "(let ((orig (symbol-function 'help-form-show))) \
           (unwind-protect (progn (fset 'help-form-show {function}) {body}) \
             (fset 'help-form-show orig)))"
    )
}

/// `read-char`, `read-event` and `read-char-exclusive` show the help and
/// return the next event; the help character is `last-input-event` while
/// the help runs, and the window layout it made is undone.
#[test]
fn oracle_read_char_calls_help_form_show() {
    let form = format!(
        "(let (log) {})",
        with_help_form_show(
            "(lambda () (push (list 'shown last-input-event) log) (split-window))",
            "(let ((help-form t))
               (list (let ((unread-command-events (list help-char ?a))) (read-char))
                     (length (window-list))
                     (let ((unread-command-events (list help-char ?\\s ?b))) (read-event))
                     (let ((unread-command-events (list help-char ?c))) (read-char-exclusive))
                     (let ((help-form nil) (unread-command-events (list help-char))) (read-char))
                     last-input-event
                     (nreverse log)))",
        )
    );
    let expect = expect_test::expect![[r#""OK (97 1 98 99 8 8 ((shown 8) (shown 8) (shown 8)))""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// An event in `help-event-list` is a help character too, and the help is
/// only shown while `help-form` is non-nil.
#[test]
fn oracle_read_char_help_event_list_needs_help_form() {
    let form = format!(
        "(let (log) {})",
        with_help_form_show(
            "(lambda () (push last-input-event log))",
            "(let ((help-event-list '(f1)))
               (list (let ((help-form t) (unread-command-events (list 'f1 ?a))) (read-event))
                     (let ((unread-command-events (list 'f1 ?a))) (read-event))
                     (nreverse log)))",
        )
    );
    let expect = expect_test::expect![[r#""OK (97 f1 (f1))""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// `read-key-sequence` reads through `read_char`, so the help character
/// never reaches the sequence.
#[test]
fn oracle_read_key_sequence_calls_help_form_show() {
    let form = format!(
        "(let (log) {})",
        with_help_form_show(
            "(lambda () (push last-input-event log))",
            "(let ((help-form t))
               (list (let ((unread-command-events (list help-char ?a))) (read-key-sequence nil))
                     (let ((unread-command-events (list help-char ?b))) (read-key))
                     (nreverse log)))",
        )
    );
    let expect = expect_test::expect![[r#""OK (\"a\" 98 (8 8))""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// A selection event read after the help is deferred like any other in
/// `read-key-sequence`, and the key read after it enters the sequence once.
#[test]
fn oracle_read_key_sequence_defers_a_selection_event_after_help() {
    let form = format!(
        "(let (log) {})",
        with_help_form_show(
            "(lambda () (push last-input-event log))",
            "(let ((help-form t)
                   (unread-command-events (list help-char (list 'switch-frame (selected-frame)) ?c)))
               (list (read-key-sequence nil) (this-command-keys-vector) log))",
        )
    );
    let expect = expect_test::expect![[r#""OK (\"c\" [99] (8))""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// A signal from `help-form-show` propagates out of the read, and the window
/// configuration is still restored.
#[test]
fn oracle_read_char_help_form_show_error_restores_windows() {
    let form = with_help_form_show(
        "(lambda () (split-window) (error \"help boom\"))",
        "(let ((help-form t) (unread-command-events (list help-char ?a)))
           (list (condition-case e (read-char) (error e)) (length (window-list))))",
    );
    let expect = expect_test::expect![[r#""OK ((error \"help boom\") 1)""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// A help character read while the help is shown nests: the inner help
/// sees the outer help's window layout, and only the outermost restore
/// returns the frame to one window.
#[test]
fn oracle_nested_help_restores_windows_once() {
    let form = format!(
        "(let (log) {})",
        with_help_form_show(
            "(lambda () (push (length (window-list)) log) (split-window))",
            "(let ((help-form t))
               (list (let ((unread-command-events (list help-char help-char ?c))) (read-char))
                     (length (window-list))
                     (let ((unread-command-events (list help-char help-char ?d))) (read-key-sequence nil))
                     (length (window-list))
                     (nreverse log)))",
        )
    );
    let expect = expect_test::expect![[r#""OK (99 1 \"d\" 1 (1 2 1 2))""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// The space that dismisses the help is dropped from the key sequence but
/// is still an input event, so `recent-keys` records it.
#[test]
fn oracle_space_after_help_is_recorded_in_recent_keys() {
    let form = with_help_form_show(
        "(lambda () nil)",
        "(let ((help-form t) (unread-command-events (list help-char ?\\s ?e)))
           (list (read-key-sequence nil) (last (append (recent-keys) nil) 3)))",
    );
    let expect = expect_test::expect![[r#""OK (\"e\" (8 32 101))""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// The read after the help runs the input method before the space test
/// (its PREV_EVENT is nil, src/keyboard.c:3255-3260, 3402, 3417), on both
/// the `read-char` and the `read-key-sequence` path: an event the input
/// method turns into a space dismisses the help, and `recent-keys` records
/// the translated events.
#[test]
fn oracle_read_after_help_applies_the_input_method_before_the_space_test() {
    let form = with_help_form_show(
        "(lambda () nil)",
        "(let* (log (help-form t)
               (input-method-function
                (lambda (c) (push c log) (list (if (= c ?a) ?\\s (1+ c))))))
           (list (let ((unread-command-events (list help-char ?a ?e))) (read-char))
                 (let ((unread-command-events (list help-char ?b))) (read-char))
                 (let ((unread-command-events (list help-char ?a ?e))) (read-key-sequence nil))
                 (let ((unread-command-events (list help-char ?b))) (read-key-sequence nil))
                 (nreverse log)
                 (last (append (recent-keys) nil) 6)))",
    );
    let expect = expect_test::expect![[
        r#""OK (102 99 \"f\" \"c\" (97 101 98 97 101 98) (99 8 32 102 8 99))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// `read-key-sequence` clears `quit-flag` after `read_char` returns
/// (src/keyboard.c:11349), and with a help character that is the event
/// read in its place.  `read-char` has no such step.
#[test]
fn oracle_read_key_sequence_clears_quit_flag_after_help() {
    let form = with_help_form_show(
        "(lambda () (setq quit-flag t))",
        "(let ((inhibit-quit t) (help-form t))
           (list (let ((unread-command-events (list help-char ?a))) (read-key-sequence nil))
                 (prog1 quit-flag (setq quit-flag nil))
                 (let ((unread-command-events (list help-char ?b))) (read-char))
                 (prog1 quit-flag (setq quit-flag nil))))",
    );
    let expect = expect_test::expect![[r#""OK (\"a\" nil 98 t)""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// `read_char` drops the `(EVENT . disabled)` wrapper a menu prompt leaves
/// on a queued event (src/keyboard.c:2621-2629), for a plain read and for
/// the read in a help character's place.
#[test]
fn oracle_read_char_unwraps_disabled_menu_events() {
    let form = with_help_form_show(
        "(lambda () nil)",
        "(list (let ((unread-command-events (list '(97 . disabled)))) (read-event))
               (let ((help-form t) (unread-command-events (list help-char '(97 . disabled))))
                 (read-event))
               (let ((help-form t) (unread-command-events (list help-char '(98 . disabled))))
                 (read-key-sequence nil)))",
    );
    let expect = expect_test::expect![[r#""OK (97 97 \"b\")""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// The help keeps its window layout when the event read after it is a mouse
/// click: `EVENT_HEAD_KIND` is `Fget` on the head symbol itself, compared
/// with `EQ` (src/keyboard.c:3404-3406).  An uninterned head whose kind is
/// `mouse-click` keeps it; a head whose kind is an uninterned `mouse-click`
/// does not.
#[test]
fn oracle_help_mouse_click_test_uses_symbol_identity() {
    let form = with_help_form_show(
        "(lambda () (split-window))",
        "(let ((help-form t) (h1 (make-symbol \"probe-click\")) (h2 'probe-click-2))
           (put h1 'event-kind 'mouse-click)
           (put h2 'event-kind (make-symbol \"mouse-click\"))
           (list (let ((unread-command-events (list help-char (list h1))))
                   (read-event) (prog1 (length (window-list)) (delete-other-windows)))
                 (let ((unread-command-events (list help-char (list h2))))
                   (read-event) (prog1 (length (window-list)) (delete-other-windows)))))",
    );
    let expect = expect_test::expect![[r#""OK (2 1)""#]];
    assert_oracle_parity_expect(&form, expect);
}
