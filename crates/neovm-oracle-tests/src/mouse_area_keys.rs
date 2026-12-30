//! Oracle parity for the key that `read_key_sequence` puts before a mouse
//! event to say where the mouse was, such as `mode-line` (src/keyboard.c,
//! emacs-31.1, a360712c9d272d950d8d8255ef74570f7e90b7d9).

use crate::common::assert_oracle_parity_expect;

/// `(rd EVENTS [MAP VECTOR]...)` reads one key sequence from EVENTS, with
/// `f13` standing for VECTOR in each translation MAP.
const PRELUDE: &str = r#"(put 'mouse-1 'event-kind 'mouse-click)
(put 'double-mouse-1 'event-kind 'mouse-click)
(put 'down-mouse-1 'event-kind 'mouse-click)
(put 'mouse-movement 'event-kind 'mouse-movement)
(defun at (type area) (list type (list nil area '(1 . 0) 0)))
(defun rd (events &rest translations)
  (let ((unread-command-events events)
        (input-decode-map (make-sparse-keymap))
        (local-function-key-map (make-sparse-keymap))
        (key-translation-map (make-sparse-keymap))
        (map (make-sparse-keymap)))
    (dolist (key '([mouse-1] [mouse-movement] [menu-bar mouse-1] [mode-line mouse-1]
                   [menu-bar mouse-movement] [?\C-c mode-line mouse-1] [?\C-c mouse-1]
                   [mode-line mode-line mouse-1]))
      (define-key map key 'ignore))
    (while translations
      (let ((to (cadr translations)))
        (define-key (symbol-value (car translations)) [f13] `(lambda (_) ',to)))
      (setq translations (cddr translations)))
    (use-local-map map)
    (condition-case err (read-key-sequence-vector nil) (error err))))"#;

fn reads(cases: &str) -> String {
    format!("(with-temp-buffer {PRELUDE} (list {cases}))")
}

#[test]
fn oracle_a_click_gets_its_area_key_after_a_prefix() {
    assert_oracle_parity_expect(
        &reads(
            r#"(rd (list (at 'mouse-1 'menu-bar)))
(rd (list ?\C-c (at 'mouse-1 'mode-line)))
(rd (list ?\C-c (at 'down-mouse-1 'mode-line) (at 'mouse-1 'mode-line)))
(rd (list ?\C-c (at 'double-mouse-1 'mode-line)))
(rd (list (at 'down-mouse-1 'menu-bar) (at 'mouse-1 'menu-bar)))"#,
        ),
        expect_test::expect![[
            r#""OK ([menu-bar (mouse-1 (nil menu-bar (1 . 0) 0))] [3 mode-line (mouse-1 (nil mode-line (1 . 0) 0))] [3 mode-line (mouse-1 (nil mode-line (1 . 0) 0))] [3 mode-line (mouse-1 (nil mode-line (1 . 0) 0))] [menu-bar (mouse-1 (nil menu-bar (1 . 0) 0))])""#
        ]],
    );
}

#[test]
fn oracle_a_click_from_a_translation_map_gets_its_area_key() {
    assert_oracle_parity_expect(
        &reads(
            r#"(rd '(f13) 'input-decode-map (vector (at 'mouse-1 'menu-bar)))
(rd '(?\C-c f13) 'input-decode-map (vector (at 'mouse-1 'mode-line)))
(rd '(f13) 'local-function-key-map (vector (at 'mouse-1 'mode-line)))
(rd '(f13) 'key-translation-map (vector (at 'mouse-1 'mode-line)))
(rd '(f13) 'input-decode-map (vector 'mode-line (at 'mouse-1 'mode-line)))
(rd (list 'f13 (at 'mouse-1 'mode-line)) 'input-decode-map (vector (at 'down-mouse-1 'menu-bar)))"#,
        ),
        expect_test::expect![[
            r#""OK ([menu-bar (mouse-1 (nil menu-bar (1 . 0) 0))] [3 mode-line (mouse-1 (nil mode-line (1 . 0) 0))] [mode-line (mouse-1 (nil mode-line (1 . 0) 0))] [mode-line (mouse-1 (nil mode-line (1 . 0) 0))] [mode-line mode-line (mouse-1 (nil mode-line (1 . 0) 0))] [mode-line (mouse-1 (nil mode-line (1 . 0) 0))])""#
        ]],
    );
}

#[test]
fn oracle_other_events_of_a_bar_get_its_key_only_from_the_keyboard() {
    assert_oracle_parity_expect(
        &reads(
            r#"(rd (list (at 'mouse-movement 'menu-bar)))
(rd (list (at 'mouse-movement 'mode-line)))
(rd '(f13) 'input-decode-map (vector (at 'mouse-movement 'menu-bar)))"#,
        ),
        expect_test::expect![[
            r#""OK ([menu-bar (mouse-movement (nil (menu-bar) (1 . 0) 0))] [(mouse-movement (nil mode-line (1 . 0) 0))] [(mouse-movement (nil menu-bar (1 . 0) 0))])""#
        ]],
    );
}

/// Each row has the keymaps that were used, the buffer they were used in, and
/// the buffer after the read. A click after a prefix key changes neither.
#[test]
fn oracle_a_sequence_that_begins_with_a_click_is_read_in_the_buffer_clicked_on() {
    assert_oracle_parity_expect(
        r#"(let ((here (get-buffer-create "area-here"))
      (there (get-buffer-create "area-there"))
      (local-function-key-map (make-sparse-keymap))
      seen)
  (put 'mouse-1 'event-kind 'mouse-click)
  (save-window-excursion
    (delete-other-windows)
    (switch-to-buffer here)
    (let* ((other (split-window))
           (click (lambda () (list 'mouse-1 (list other 1 '(0 . 0) 0)))))
      (set-window-buffer other there)
      (dolist (buffer (list here there))
        (with-current-buffer buffer
          (use-local-map (make-sparse-keymap))
          (dolist (key '([mouse-1] [?\C-c mouse-1]))
            (define-key (current-local-map) key
              `(menu-item "" ignore
                :filter ,(let ((map (buffer-name)))
                           (lambda (command)
                             (push (list map (buffer-name)) seen)
                             command)))))))
      (mapcar
       (lambda (events)
         (setq seen nil)
         (let ((unread-command-events events)
               (input-decode-map (make-sparse-keymap)))
           (define-key input-decode-map [f13]
             `(lambda (_) ',(vector (funcall click))))
           (read-key-sequence-vector nil))
         (list (delete-dups seen) (buffer-name)))
       (list (list (funcall click)) (list 'f13)
             (list ?\C-c (funcall click)) (list ?\C-c 'f13))))))"#,
        expect_test::expect![[
            r#""OK ((((\"area-there\" \"area-there\")) \"area-here\") (((\"area-there\" \"area-there\")) \"area-here\") (((\"area-here\" \"area-here\")) \"area-here\") (((\"area-here\" \"area-here\")) \"area-here\"))""#
        ]],
    );
}
