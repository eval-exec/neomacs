//! Oracle parity tests for `self-insert-command` (src/cmds.c).

use crate::common::assert_oracle_parity_expect;

#[test]
fn oracle_self_insert_translates_the_character() {
    assert_oracle_parity_expect(
        r#"(let ((translation-table-for-input (make-translation-table '((?a . ?b)))))
             (with-temp-buffer
               (self-insert-command 2 ?a)
               (self-insert-command 1 ?c)
               (list (buffer-string) last-command-event)))"#,
        expect_test::expect![[r#""OK (\"bbc\" 99)""#]],
    );
}

#[test]
fn oracle_self_insert_accepts_every_character() {
    assert_oracle_parity_expect(
        r#"(let (rows)
             (dolist (character (list #x3fffff #x3fff80 #xd800 #x110000 #x3fff7f 233 #x4e00))
               (dolist (multibyte '(t nil))
                 (dolist (mode '(nil overwrite-mode-textual))
                   (with-temp-buffer
                     (set-buffer-multibyte multibyte)
                     (insert "abc")
                     (goto-char 1)
                     (setq overwrite-mode mode)
                     (self-insert-command 2 character)
                     (push (list (append (buffer-string) nil) (point)) rows)))))
             (reverse rows))"#,
        expect_test::expect![[
            r#""OK (((4194303 4194303 97 98 99) 3) ((4194303 4194303) 3) ((255 255 97 98 99) 3) ((255 255) 3) ((4194176 4194176 97 98 99) 3) ((4194176 4194176) 3) ((128 128 97 98 99) 3) ((128 128) 3) ((55296 55296 97 98 99) 3) ((55296 55296 99) 3) ((0 0 97 98 99) 3) ((0 0 99) 3) ((1114112 1114112 97 98 99) 3) ((1114112 1114112 99) 3) ((0 0 97 98 99) 3) ((0 0 99) 3) ((4194175 4194175 97 98 99) 3) ((4194175 4194175 99) 3) ((127 127 97 98 99) 3) ((127 127 99) 3) ((233 233 97 98 99) 3) ((233 233 99) 3) ((233 233 97 98 99) 3) ((233 233 99) 3) ((19968 19968 97 98 99) 3) ((19968 19968) 3) ((0 0 97 98 99) 3) ((0 0) 3))""#
        ]],
    );
}

/// Overwriting is one replacement: one pair of change hooks, one undo record,
/// and the old text's markers and text properties stay.
#[test]
fn oracle_self_insert_overwrites_with_one_replacement() {
    assert_oracle_parity_expect(
        r#"(let (rows)
             (dolist (mode '(overwrite-mode-textual overwrite-mode-binary))
               (dolist (character '(?z ?漢 ?\t))
                 (dolist (count '(1 2))
                   (with-temp-buffer
                     (insert (propertize "a" 'p 'a) (propertize "b" 'p 'b)
                             (propertize "c" 'p 'c 'rear-nonsticky t)
                             (propertize "漢" 'p 'k) (propertize "d" 'p 'd))
                     (goto-char 2)
                     (setq buffer-undo-list nil overwrite-mode mode)
                     (let ((after (copy-marker 3)) (advancing (copy-marker 2 t)) (at (copy-marker 2))
                           changes)
                       (add-hook 'before-change-functions
                                 (lambda (beg end) (push (list beg end) changes)) nil t)
                       (add-hook 'after-change-functions
                                 (lambda (beg end length) (push (list beg end length) changes)) nil t)
                       (self-insert-command count character)
                       (push (list (buffer-string) (point) changes buffer-undo-list
                                   (mapcar #'marker-position (list after advancing at)))
                             rows))))))
             (reverse rows))"#,
        expect_test::expect![[
            r#""OK ((#(\"azc漢d\" 0 1 (p a) 1 2 (p b) 2 3 (p c rear-nonsticky t) 3 4 (p k) 4 5 (p d)) 3 ((2 3 1) (2 3)) ((#(\"b\" 0 1 (p b)) . 2) (3 . 4)) (3 2 2)) (#(\"azz漢d\" 0 1 (p a) 1 2 (p b) 2 3 (p c rear-nonsticky t) 3 4 (p k) 4 5 (p d)) 4 ((2 4 2) (2 4)) ((#(\"bc\" 0 1 (p b) 1 2 (p c rear-nonsticky t)) . 2) (4 . 6)) (2 2 2)) (#(\"a漢漢d\" 0 1 (p a) 1 2 (p c rear-nonsticky t) 2 3 (p k) 3 4 (p d)) 3 ((2 3 2) (2 4)) ((#(\"bc\" 0 1 (p b) 1 2 (p c rear-nonsticky t)) . 2) (4 . 5)) (2 2 2)) (#(\"a漢漢d\" 0 1 (p a) 1 2 (p c rear-nonsticky t) 2 3 (p k) 3 4 (p d)) 4 ((2 4 3) (2 5)) ((#(\"bc漢\" 0 1 (p b) 1 2 (p c rear-nonsticky t) 2 3 (p k)) . 2) (5 . 7)) (2 2 2)) (#(\"a\t\" 0 1 (p a) 1 2 (p d)) 3 ((2 3 4) (2 6)) ((#(\"bc漢d\" 0 1 (p b) 1 2 (p c rear-nonsticky t) 2 3 (p k) 3 4 (p d)) . 2) (6 . 7)) (2 2 2)) (#(\"a\t\t\" 0 1 (p a) 1 2 (p k) 2 3 (p d)) 4 ((2 4 4) (2 6)) ((#(\"bc漢d\" 0 1 (p b) 1 2 (p c rear-nonsticky t) 2 3 (p k) 3 4 (p d)) . 2) (6 . 8)) (2 2 2)) (#(\"azc漢d\" 0 1 (p a) 1 2 (p b) 2 3 (p c rear-nonsticky t) 3 4 (p k) 4 5 (p d)) 3 ((2 3 1) (2 3)) ((#(\"b\" 0 1 (p b)) . 2) (3 . 4)) (3 2 2)) (#(\"azz漢d\" 0 1 (p a) 1 2 (p b) 2 3 (p c rear-nonsticky t) 3 4 (p k) 4 5 (p d)) 4 ((2 4 2) (2 4)) ((#(\"bc\" 0 1 (p b) 1 2 (p c rear-nonsticky t)) . 2) (4 . 6)) (2 2 2)) (#(\"a漢c漢d\" 0 1 (p a) 1 2 (p b) 2 3 (p c rear-nonsticky t) 3 4 (p k) 4 5 (p d)) 3 ((2 3 1) (2 3)) ((#(\"b\" 0 1 (p b)) . 2) (3 . 4)) (3 2 2)) (#(\"a漢漢漢d\" 0 1 (p a) 1 2 (p b) 2 3 (p c rear-nonsticky t) 3 4 (p k) 4 5 (p d)) 4 ((2 4 2) (2 4)) ((#(\"bc\" 0 1 (p b) 1 2 (p c rear-nonsticky t)) . 2) (4 . 6)) (2 2 2)) (#(\"a\tc漢d\" 0 1 (p a) 1 2 (p b) 2 3 (p c rear-nonsticky t) 3 4 (p k) 4 5 (p d)) 3 ((2 3 1) (2 3)) ((#(\"b\" 0 1 (p b)) . 2) (3 . 4)) (3 2 2)) (#(\"a\t\t漢d\" 0 1 (p a) 1 2 (p b) 2 3 (p c rear-nonsticky t) 3 4 (p k) 4 5 (p d)) 4 ((2 4 2) (2 4)) ((#(\"bc\" 0 1 (p b) 1 2 (p c rear-nonsticky t)) . 2) (4 . 6)) (2 2 2)))""#
        ]],
    );
}

#[test]
fn oracle_self_insert_does_not_call_redefined_primitives() {
    assert_oracle_parity_expect(
        r#"(let (called)
             (dolist (name '(char-width current-column move-to-column insert-and-inherit goto-char))
               (let ((original (symbol-function name)))
                 (with-temp-buffer
                   (insert "abcdef")
                   (goto-char 2)
                   (setq overwrite-mode 'overwrite-mode-textual)
                   (unwind-protect
                       (progn
                         (fset name (lambda (&rest arguments)
                                      (push name called)
                                      (apply original arguments)))
                         (self-insert-command 1 ?z))
                     (fset name original)))))
             called)"#,
        expect_test::expect![[r#""OK nil""#]],
    );
}

#[test]
fn oracle_self_insert_sets_the_event_before_it_checks_the_count() {
    assert_oracle_parity_expect(
        r#"(with-temp-buffer
             (setq last-command-event ?z)
             (list (condition-case err (self-insert-command -1 ?q) (error err))
                   last-command-event
                   (buffer-string)))"#,
        expect_test::expect![[r#""OK ((error \"Negative repetition argument -1\") 113 \"\")""#]],
    );
}

/// The undo boundary depends on whether the buffer changed, not on what
/// `expand-abbrev` returned.
#[test]
fn oracle_self_insert_after_an_abbrev() {
    assert_oracle_parity_expect(
        r#"(progn
             (fset 'self-insert-test-hook (lambda () nil))
             (fset 'self-insert-test-quiet-hook (lambda () nil))
             (put 'self-insert-test-quiet-hook 'no-self-insert t)
             (fset 'self-insert-test-abbrev 'self-insert-test-hook)
             (fset 'self-insert-test-quiet-abbrev 'self-insert-test-quiet-hook)
             (let ((original (symbol-function 'expand-abbrev)) rows)
               (unwind-protect
                   (dolist (result '(nil t self-insert-test-abbrev self-insert-test-quiet-abbrev "s"))
                     (dolist (edit '(nil t))
                       (with-temp-buffer
                         (insert "foo")
                         (setq abbrev-mode t undo-auto--this-command-amalgamating 'keep)
                         (fset 'expand-abbrev (lambda () (when edit (insert "!")) result))
                         (self-insert-command 1 ?\s)
                         (push (list (buffer-string) undo-auto--this-command-amalgamating) rows))))
                 (fset 'expand-abbrev original))
               (reverse rows)))"#,
        expect_test::expect![[
            r#""OK ((\"foo \" t) (\"foo! \" nil) (\"foo \" t) (\"foo! \" nil) (\"foo \" t) (\"foo! \" nil) (\"foo\" t) (\"foo!\" t) (\"foo \" t) (\"foo! \" nil))""#
        ]],
    );
}
