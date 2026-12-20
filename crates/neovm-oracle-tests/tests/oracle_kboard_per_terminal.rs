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

/// GNU's C code reads and writes `current_kboard`, the keyboard input comes
/// from, not the selected frame's keyboard, and `select-frame` does not
/// change it: `read_key_sequence` translates with its maps
/// (`src/keyboard.c:11028-11029`).  Opening the first tty terminal
/// makes its keyboard current (`init_tty`, `src/term.c:4787-4793`) while the
/// initial frame stays selected, so the two differ here.
#[test]
fn kboard_c_code_uses_the_current_keyboard_not_the_selected_frames() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let terminal = TestTerminal::new();
    let form = format!(
        r#"(let* ((f {SECOND_TERMINAL_FRAME})
       (outer-km (make-sparse-keymap))
       (inner-km (make-sparse-keymap)))
  (define-key outer-km "a" 'neo-outer-otlm)
  (define-key inner-km "a" 'neo-inner-otlm)
  (defalias 'neo-kb-cmd (lambda () (interactive) 'ran))
  (global-set-key (kbd "C-c z") 'neo-kb-cmd)
  (defalias 'neo-kb-ci
    (lambda (x) (interactive (progn (setq last-command 'clobbered) (list 1))) x))
  (list
   :otlm (prog1
             (list (progn (setq overriding-terminal-local-map outer-km)
                          (key-binding "a"))
                   (progn (with-selected-frame f
                            (setq overriding-terminal-local-map inner-km))
                          (key-binding "a"))
                   (and (memq inner-km (current-active-maps t)) t)
                   (and (memq outer-km (current-active-maps t)) t))
           (setq overriding-terminal-local-map nil)
           (with-selected-frame f (setq overriding-terminal-local-map nil)))
   :callint (progn
              (setq last-command 'outer-last)
              (with-selected-frame f (setq last-command 'inner-last))
              (call-interactively 'neo-kb-ci)
              (list last-command (with-selected-frame f last-command)))
   :kbd-macro (progn
                (setq last-command 'outer-last real-last-command 'outer-real)
                (with-selected-frame f
                  (setq last-command 'inner-last real-last-command 'inner-real))
                (execute-kbd-macro (kbd "C-c z"))
                (list last-command real-last-command
                      (with-selected-frame f (list last-command real-last-command))))
   :prefix-arg (progn
                 (setq prefix-arg 7)
                 (with-selected-frame f (setq prefix-arg 8))
                 (execute-kbd-macro (kbd "C-c z"))
                 (list prefix-arg (with-selected-frame f prefix-arg)))
   :read-key (progn
               (with-selected-frame f (define-key input-decode-map [f23] [?Y]))
               (define-key input-decode-map [f22] [?Z])
               (list (let ((unread-command-events '(f23)))
                       (read-key-sequence-vector nil))
                     (let ((unread-command-events '(f22)))
                       (read-key-sequence-vector nil))
                     (with-selected-frame f
                       (let ((unread-command-events '(f22)))
                         (read-key-sequence-vector nil)))))))"#
    );
    common::assert_oracle_parity_with_env_expect(
        &form,
        &[("KBOARD_TEST_TTY", &terminal.name)],
        expect_test::expect![[
            r#""OK (:otlm (self-insert-command neo-inner-otlm t nil) :callint (clobbered inner-last) :kbd-macro (outer-last outer-real (neo-kb-cmd neo-kb-cmd)) :prefix-arg (nil nil) :read-key ([89] [f22] [f22]))""#
        ]],
    );
    terminal.finish();
}

/// GNU `temporarily_switch_to_single_kboard` (`src/keyboard.c:918-943`):
/// a command (`funcall-interactively`) locks input to the current keyboard,
/// so a minibuffer read or recursive edit on another terminal's frame is
/// refused, while one on the current keyboard's frame reads normally.
/// `multiple-terminals-merge-keyboards` lifts the lock.  After
/// `make-terminal-frame` the new tty's keyboard is current (`init_tty`) and
/// the initial frame, terminal 0, stays selected.
///
/// No row reads `minibuffer-depth` after the refused minibuffer read: GNU
/// raises `minibuf_level` before taking the lock (`src/minibuf.c:664`) and
/// records the unwind that lowers it only after (`src/minibuf.c:741`), so a
/// refusal leaves the level at 1 with no minibuffer.  Neomacs's depth is its
/// session stack, and a refused read leaves it unchanged.
#[test]
fn kboard_input_lock_refuses_another_terminals_frame() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let terminal = TestTerminal::new();
    let form = format!(
        r#"(let* ((f {SECOND_TERMINAL_FRAME}))
  (defvar neo-kl-result nil)
  (defalias 'neo-kl-read
    (lambda () (interactive)
      (setq neo-kl-result (condition-case err (read-string "x: ") (error err)))))
  (defalias 'neo-kl-read-inner
    (lambda () (interactive)
      (setq neo-kl-result
            (condition-case err (with-selected-frame f (read-string "x: ")) (error err)))))
  (global-set-key (kbd "C-c l") 'neo-kl-read)
  (global-set-key (kbd "C-c i") 'neo-kl-read-inner)
  (list
   :inner-minibuffer (progn (setq neo-kl-result 'unset)
                            (execute-kbd-macro (kbd "C-c i a b RET"))
                            neo-kl-result)
   :merged (let ((multiple-terminals-merge-keyboards t))
             (setq neo-kl-result 'unset)
             (execute-kbd-macro (kbd "C-c l c d RET"))
             neo-kl-result)
   :outer-recursive-edit (condition-case err
                             (funcall-interactively (lambda () (recursive-edit)))
                           (error err))
   :inner-recursive-edit (condition-case err
                             (funcall-interactively
                              (lambda ()
                                (with-selected-frame f
                                  (let ((unread-command-events (list ?\C-\])))
                                    (recursive-edit)))))
                           (quit 'aborted)
                           (error err))
   :outer-minibuffer (progn (setq neo-kl-result 'unset)
                            (execute-kbd-macro (kbd "C-c l"))
                            neo-kl-result)
   :unlocked (condition-case err
                 (let ((unread-command-events (list ?\C-\])))
                   (recursive-edit))
               (quit 'aborted)
               (error err))))"#
    );
    common::assert_oracle_parity_with_env_expect(
        &form,
        &[("KBOARD_TEST_TTY", &terminal.name)],
        expect_test::expect![[
            r#""OK (:inner-minibuffer \"ab\" :merged \"cd\" :outer-recursive-edit (error \"Terminal 0 is locked, cannot read from it\") :inner-recursive-edit aborted :outer-minibuffer (error \"Terminal 0 is locked, cannot read from it\") :unlocked aborted)""#
        ]],
    );
    terminal.finish();
}
