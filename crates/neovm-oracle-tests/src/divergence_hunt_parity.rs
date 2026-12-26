//! GNU Emacs 31.1 parity for eight valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `set_initial_minibuffer_mode` (`src/emacs.c:2635`,
/// `src/minibuf.c:2248-2251`, `1005-1021`) puts ` *Minibuf-0*` in
/// `minibuffer-inactive-mode` before the command loop.
#[test]
fn oracle_minibuf0_starts_in_minibuffer_inactive_mode() {
    let form = r#"(with-current-buffer " *Minibuf-0*" major-mode)"#;
    let expect = expect_test::expect![[r#""OK minibuffer-inactive-mode""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmap_keymap` (`src/keymap.c:639-641`) calls `map-keymap-sorted`
/// when SORT-FIRST is non-nil.
#[test]
fn oracle_map_keymap_sort_first_calls_map_keymap_sorted() {
    let form = r#"(let ((m (make-sparse-keymap))
      log)
  (define-key m "b" 'b)
  (define-key m "a" 'a)
  (fset 'map-keymap-sorted (lambda (&rest _) (push 'sorted log)))
  (map-keymap #'ignore m t)
  log)"#;
    let expect = expect_test::expect![[r#""OK (sorted)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdefvaralias` (`src/eval.c:688-700`) warns through
/// `display-warning` when aliasing overwrites a bound value.
#[test]
fn oracle_defvaralias_warns_when_overwriting_bound_value() {
    let form = r#"(let (log)
  (fset 'display-warning (lambda (&rest a) (push a log)))
  (defvar dw-a 1)
  (defvar dw-b 2)
  (defvaralias 'dw-a 'dw-b)
  log)"#;
    let expect = expect_test::expect![[
        r#""OK (((defvaralias losing-value dw-a) \"Overwriting value of ‘dw-a’ by aliasing to ‘dw-b’\"))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fself_insert_command` (`src/cmds.c:287-288`) calls
/// `undo-auto-amalgamate` when N is less than 2, including N = 0, and
/// still runs `post-self-insert-hook`.
#[test]
fn oracle_self_insert_command_zero_amalgamates_and_runs_hook() {
    let form = r#"(with-temp-buffer
  (let (log)
    (fset 'undo-auto-amalgamate (lambda () (push 'amalg log)))
    (let ((post-self-insert-hook (list (lambda () (push 'post log)))))
      (self-insert-command 0 ?a))
    (nreverse log)))"#;
    let expect = expect_test::expect![[r#""OK (amalg post)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fother_window_for_scrolling` (`src/window.c:7071-7076`) uses
/// `other-window-scroll-buffer`, displaying that buffer when needed.
#[test]
fn oracle_other_window_for_scrolling_honors_scroll_buffer() {
    let form = r#"(progn
  (split-window)
  (let* ((log nil)
         (other-window-scroll-buffer (get-buffer-create "osb")))
    (advice-add 'display-buffer :before
                (lambda (&rest a) (push (cdr a) log)))
    (list (buffer-name (window-buffer (other-window-for-scrolling)))
          log)))"#;
    let expect = expect_test::expect![[r#""OK (\"osb\" ((t nil)))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `back_comment` lossage (`src/syntax.c:919-931`) asks
/// `find_defun_start`, which calls `syntax-ppss` when
/// `comment-use-syntax-ppss` is non-nil (`src/syntax.c:600-603`).
#[test]
fn oracle_forward_comment_backward_calls_syntax_ppss() {
    let form = r#"(with-temp-buffer
  (emacs-lisp-mode)
  (insert "a ; b \" c\n")
  (let (log
        (orig (symbol-function 'syntax-ppss)))
    (fset 'syntax-ppss
          (lambda (&rest a)
            (push a log)
            (apply orig a)))
    (goto-char (point-max))
    (forward-comment -1)
    (length log)))"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finsert_file_contents` with REPLACE (`src/fileio.c:4215-4217`)
/// records window points through `get_window_points_and_markers`, which
/// calls `get-buffer-window-list` (`src/fileio.c:3984-3986`).
#[test]
fn oracle_insert_file_contents_replace_lists_buffer_windows() {
    let form = r#"(let ((f (make-temp-file "ifc" nil nil "abc\n"))
      (n 0))
  (advice-add 'get-buffer-window-list :before
              (lambda (&rest _) (setq n (1+ n))))
  (with-temp-buffer
    (insert-file-contents f nil nil nil t))
  n)"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU obsolete opcode 0164 (`src/bytecode.c:1484-1485`) calls the
/// current `interactive-p` function cell.
#[test]
fn oracle_bytecode_opcode_0164_calls_interactive_p() {
    let form = r#"(progn
  (fset 'interactive-p (lambda () 'cell))
  (funcall (make-byte-code nil "\164\207" [] 1)))"#;
    let expect = expect_test::expect![[r#""OK cell""#]];
    assert_oracle_parity_expect(form, expect);
}
