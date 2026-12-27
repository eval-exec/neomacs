//! Oracle parity for the places GNU's minibuffer C calls a Lisp function by
//! name (src/minibuf.c and src/emacs.c at emacs-31.1,
//! a360712c9d272d950d8d8255ef74570f7e90b7d9).
//!
//! - `read_minibuf` calls `record-window-buffer` on the minibuffer window
//!   (minibuf.c:692), `activate-input-method` for an inherited input method
//!   (minibuf.c:897-899), `minibuffer-inactive-mode` in the depth-0
//!   minibuffer once the new depth is entered (minibuf.c:822-823 through
//!   `set_minibuffer_mode`, 1005-1024), and `add-to-history` with HISTVAR as
//!   given and the very string it returns (minibuf.c:946-974).
//! - `init_emacs` puts ` *Minibuf-0*` in `minibuffer-inactive-mode` before
//!   the first `recursive-edit` (emacs.c:2615-2636).
//! - `Fread_buffer` builds its prompt with `format-prompt` and completes
//!   with `buffer-name-history` (minibuf.c:1531-1575).
//!
//! Each form drives the minibuffer with `execute-kbd-macro`, so the reads
//! run in the command loop under `-batch` too.

use crate::common::assert_oracle_parity_expect;

/// One `read-from-minibuffer` records the minibuffer window's buffer once.
#[test]
fn oracle_read_from_minibuffer_calls_record_window_buffer() {
    let form = r#"(let (calls)
  (advice-add 'record-window-buffer :before (lambda (&rest a) (push a calls)))
  (global-set-key [f5] (lambda () (interactive) (read-from-minibuffer "x: ")))
  (execute-kbd-macro [f5 ?a return])
  (mapcar (lambda (a) (eq (car a) (minibuffer-window))) calls))"#;
    let expect = expect_test::expect![[r#""OK (t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// INHERIT-INPUT-METHOD passes the caller's `current-input-method` to
/// `activate-input-method`; without it, nothing is activated.
#[test]
fn oracle_read_from_minibuffer_inherits_the_input_method() {
    let form = r#"(let (calls)
  (advice-add 'activate-input-method :override (lambda (im) (push im calls)))
  (global-set-key [f5] (lambda () (interactive)
    (with-temp-buffer (setq current-input-method "probe-im")
      (read-from-minibuffer "x: " nil nil nil nil nil t))))
  (global-set-key [f6] (lambda () (interactive)
    (with-temp-buffer (setq current-input-method "probe-other")
      (read-from-minibuffer "x: "))))
  (execute-kbd-macro [f5 ?a return f6 ?b return])
  calls)"#;
    let expect = expect_test::expect![[r#""OK (\"probe-im\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `add-to-history` is called for HIST t too, and receives the string that
/// `read-from-minibuffer` returns.
#[test]
fn oracle_read_from_minibuffer_calls_add_to_history() {
    let form = r#"(let (calls r)
  (defvar probe-h nil)
  (advice-add 'add-to-history :before (lambda (&rest a) (push (car a) calls)))
  (global-set-key [f5] (lambda () (interactive) (read-from-minibuffer "x: " nil nil nil t)))
  (global-set-key [f6] (lambda () (interactive)
    (setq r (read-from-minibuffer "x: " nil nil nil 'probe-h))))
  (execute-kbd-macro [f5 ?a return f6 ?b return])
  (list calls (eq r (car probe-h)) probe-h))"#;
    let expect = expect_test::expect![[r#""OK ((probe-h t) t (\"b\"))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// With READ non-nil, the string is parsed after `add-to-history`, so a
/// history function that changes the string object changes what is read.
#[test]
fn oracle_read_from_minibuffer_reads_the_string_after_add_to_history() {
    let form = r#"(let (r)
  (advice-add 'add-to-history :before (lambda (_var entry) (aset entry 0 ?4)))
  (global-set-key [f5] (lambda () (interactive) (setq r (read-from-minibuffer "x: " nil nil t))))
  (execute-kbd-macro [f5 ?1 ?2 ?3 return])
  (list r (car minibuffer-history)))"#;
    let expect = expect_test::expect![[r#""OK (423 \"423\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// ` *Minibuf-0*` is in `minibuffer-inactive-mode` from startup.
#[test]
fn oracle_initial_minibuffer_is_inactive_mode() {
    let form = r#"(with-current-buffer " *Minibuf-0*" major-mode)"#;
    let expect = expect_test::expect![[r#""OK minibuffer-inactive-mode""#]];
    assert_oracle_parity_expect(form, expect);
}

/// During one read, `minibuffer-inactive-mode` runs in ` *Minibuf-0*` at
/// depth 1, then in the used minibuffer at depth 0 on exit.
#[test]
fn oracle_read_from_minibuffer_resets_the_depth_zero_minibuffer() {
    let form = r#"(let (calls)
  (advice-add 'minibuffer-inactive-mode :before
              (lambda (&rest _) (push (list (minibuffer-depth) (buffer-name)) calls)))
  (global-set-key [f5] (lambda () (interactive) (read-from-minibuffer "x: ")))
  (execute-kbd-macro [f5 ?a return])
  (nreverse calls))"#;
    let expect = expect_test::expect![[r#""OK ((1 \" *Minibuf-0*\") (0 \" *Minibuf-1*\"))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `read-buffer` calls `format-prompt` with the prompt minus its colon and
/// the default (the car of a list, the name of a buffer), and records the
/// chosen default in `buffer-name-history`.
#[test]
fn oracle_read_buffer_calls_format_prompt() {
    let form = r#"(let (calls r)
  (advice-add 'format-prompt :before (lambda (&rest a) (push a calls)))
  (setq buffer-name-history nil minibuffer-history nil)
  (global-set-key [f5] (lambda () (interactive)
    (push (read-buffer "B: " '("*scratch*" "x")) r)))
  (global-set-key [f6] (lambda () (interactive)
    (push (read-buffer "C: " (get-buffer "*Messages*")) r)))
  (global-set-key [f7] (lambda () (interactive) (push (read-buffer "D: ") r)))
  (execute-kbd-macro [f5 return f6 return f7 ?x return])
  (list (nreverse calls) (nreverse r) buffer-name-history minibuffer-history))"#;
    let expect = expect_test::expect![[
        r#""OK (((\"B\" \"*scratch*\") (\"C\" \"*Messages*\")) (\"*scratch*\" \"*Messages*\" \"x\") (\"x\" \"*Messages*\" \"*scratch*\") nil)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// `read-from-minibuffer` sets an unbound history variable with `set`
/// (minibuf.c:764-770), so its watchers run before the input method of the
/// calling buffer is captured (minibuf.c:772-777).
#[test]
fn oracle_read_from_minibuffer_captures_input_method_after_history_watchers() {
    let form = r#"(let (calls)
  (defvar probe-hw)
  (makunbound 'probe-hw)
  (add-variable-watcher 'probe-hw (lambda (&rest _) (setq current-input-method "new")))
  (advice-add 'activate-input-method :override (lambda (im) (push im calls)))
  (global-set-key [f5] (lambda () (interactive)
    (with-temp-buffer (setq current-input-method "old")
      (read-from-minibuffer "x: " nil nil nil 'probe-hw nil t))))
  (execute-kbd-macro [f5 ?a return])
  calls)"#;
    let expect = expect_test::expect![[r#""OK (\"new\")""#]];
    assert_oracle_parity_expect(form, expect);
}
