//! Per-terminal `DEFVAR_KBOARD` variables from GNU Emacs 31.1.
//!
//! Every terminal has its own keyboard, and `kboard_for_bindings`
//! (`src/data.c:1314-1330`) reads, sets and let-binds the selected frame's
//! keyboard's slot.  A second terminal, opened here with `make-terminal-frame`
//! on a test-owned pseudo terminal, starts every slot from `init_kboard`
//! (`src/keyboard.c:13108-13134`).  A `let` binding records the keyboard it
//! bound (`specbind`, `src/eval.c`), so selecting another frame inside it
//! reads that frame's keyboard, and unwinding restores the bound one.

#![cfg(unix)]

use crate::common;

#[path = "../src/tty_test_terminal.rs"]
mod tty_test_terminal;

use common::return_if_neovm_enable_oracle_proptest_not_set;
use tty_test_terminal::TestTerminal;

const SECOND_TERMINAL_FRAME: &str = r#"
  (make-terminal-frame
    (list (cons 'tty (getenv "KBOARD_TEST_TTY")) '(tty-type . "xterm-256color")))"#;

/// The command-loop slots: a fresh keyboard starts nil, a store stays in the
/// selected frame's keyboard, and a binding belongs to the keyboard it bound.
#[test]
fn kboard_command_variables_are_per_terminal() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let terminal = TestTerminal::new();
    let form = format!(
        r#"(let* ((f {SECOND_TERMINAL_FRAME})
       (outer (selected-frame)))
  (setq last-command 'outer prefix-arg 5)
  (list
   :same-terminal (eq (frame-terminal f) (frame-terminal outer))
   :new-kboard (with-selected-frame f
                 (list last-command prefix-arg
                       (progn (setq last-command 'inner) last-command)))
   :outer-after last-command
   :inner-again (with-selected-frame f last-command)
   :let-outer (let ((last-command 'let-bound))
                (list last-command (with-selected-frame f last-command)))
   :after-let last-command
   :let-inside (with-selected-frame f
                 (let ((last-command 'in-let))
                   (select-frame outer)
                   (prog1 last-command (select-frame f))))
   :inner-after-let (with-selected-frame f last-command)
   :default-value (list (default-value 'last-command)
                        (with-selected-frame f (default-value 'last-command)))
   :set-default (progn (with-selected-frame f (set-default 'prefix-arg 'inner-default))
                       (list prefix-arg (with-selected-frame f prefix-arg)))
   :local-var-p (local-variable-p 'last-command)
   :kbd-macro (with-selected-frame f (list defining-kbd-macro last-kbd-macro))))"#
    );
    common::assert_oracle_parity_with_env_expect(
        &form,
        &[("KBOARD_TEST_TTY", &terminal.name)],
        expect_test::expect![[
            r#""OK (:same-terminal nil :new-kboard (nil nil inner) :outer-after outer :inner-again inner :let-outer (let-bound inner) :after-let outer :let-inside outer :inner-after-let inner :default-value (outer inner) :set-default (5 inner-default) :local-var-p nil :kbd-macro (nil nil))""#
        ]],
    );
    terminal.finish();
}

/// `default-minibuffer-frame` (`src/frame.c:7556`) is one of the slots: a
/// new keyboard has none, and naming one on the second terminal leaves the
/// first terminal's untouched.
#[test]
fn kboard_default_minibuffer_frame_is_per_terminal() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let terminal = TestTerminal::new();
    let form = format!(
        r#"(let* ((f {SECOND_TERMINAL_FRAME})
       (outer (selected-frame))
       (outer-before default-minibuffer-frame))
  (list
   :new-kboard (with-selected-frame f default-minibuffer-frame)
   :set-inner (progn (with-selected-frame f (setq default-minibuffer-frame f))
                     (list (eq default-minibuffer-frame outer-before)
                           (with-selected-frame f (eq default-minibuffer-frame f))))
   :let-inner (with-selected-frame f
                (let ((default-minibuffer-frame 'bound))
                  (list default-minibuffer-frame
                        (with-selected-frame outer
                          (eq default-minibuffer-frame outer-before)))))
   :after-let (with-selected-frame f (eq default-minibuffer-frame f))
   :window-system (list window-system (with-selected-frame f window-system))))"#
    );
    common::assert_oracle_parity_with_env_expect(
        &form,
        &[("KBOARD_TEST_TTY", &terminal.name)],
        expect_test::expect![[
            r#""OK (:new-kboard nil :set-inner (t t) :let-inner (bound t) :after-let t :window-system (nil nil))""#
        ]],
    );
    terminal.finish();
}
