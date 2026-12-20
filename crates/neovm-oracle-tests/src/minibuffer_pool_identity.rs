//! Oracle parity tests for minibuffer identity: GNU `Vminibuffer_list`.
//!
//! GNU `src/minibuf.c` decides whether a buffer is a minibuffer by identity
//! against `Vminibuffer_list` (`Fminibufferp`, `Finnermost_minibuffer_p`,
//! `Fminibuffer_prompt_end`), never by the buffer's name. `get_minibuffer`
//! fills that list one depth at a time.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

use crate::common::{assert_ok_eq, eval_oracle_and_neovm_expect};

#[test]
fn oracle_renamed_minibuffer_is_still_a_minibuffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    let (oracle, neovm) = eval_oracle_and_neovm_expect(
        r#"(let ((mini (window-buffer (minibuffer-window))))
  (with-current-buffer mini
    (rename-buffer "neovm-renamed-mini")
    (unwind-protect
        (list (minibufferp mini) (minibufferp "neovm-renamed-mini")
              (minibufferp))
      (rename-buffer " *Minibuf-0*"))))"#,
        expect,
    );
    assert_ok_eq("(t t t)", &oracle, &neovm);
}

#[test]
fn oracle_buffer_named_like_a_minibuffer_is_not_one() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (nil nil nil nil)""#]];
    let (oracle, neovm) = eval_oracle_and_neovm_expect(
        r#"(let ((fake (get-buffer-create " *Minibuf-7*")))
  (unwind-protect
      (list (minibufferp fake) (minibufferp fake t)
            (minibufferp " *Minibuf-7*")
            (with-current-buffer fake (minibufferp)))
    (kill-buffer fake)))"#,
        expect,
    );
    assert_ok_eq("(nil nil nil nil)", &oracle, &neovm);
}

#[test]
fn oracle_inactive_minibuffer_is_innermost_at_level_zero() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (0 t nil nil)""#]];
    let (oracle, neovm) = eval_oracle_and_neovm_expect(
        r#"(let ((mini (window-buffer (minibuffer-window))))
  (list (minibuffer-depth)
        (innermost-minibuffer-p mini)
        (minibufferp mini t)
        (innermost-minibuffer-p (get-buffer-create "*scratch*"))))"#,
        expect,
    );
    assert_ok_eq("(0 t nil nil)", &oracle, &neovm);
}

#[test]
fn oracle_prompt_end_is_measured_in_the_inactive_minibuffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (4 \"x\" 1)""#]];
    let (oracle, neovm) = eval_oracle_and_neovm_expect(
        r#"(let ((mini (window-buffer (minibuffer-window))))
  (list
   (with-current-buffer mini
     (let ((inhibit-read-only t))
       (erase-buffer)
       (insert (propertize "P: " 'field t) "x")
       (prog1 (minibuffer-prompt-end) (erase-buffer))))
   (with-current-buffer mini
     (let ((inhibit-read-only t))
       (insert (propertize "P: " 'field t) "x")
       (prog1 (minibuffer-contents-no-properties) (erase-buffer))))
   (with-temp-buffer
     (insert (propertize "P: " 'field t) "x")
     (minibuffer-prompt-end))))"#,
        expect,
    );
    assert_ok_eq(r#"(4 "x" 1)"#, &oracle, &neovm);
}

/// A live minibuffer is found by its slot in `Vminibuffer_list`, not by its
/// name: renamed, it is still live, innermost and in the innermost command
/// loop (`live_minibuffer_p`, `Finnermost_minibuffer_p`,
/// `Fminibuffer_innermost_command_loop_p`, `src/minibuf.c:387-450`), and a
/// buffer that takes its old name is none of these.
#[test]
fn oracle_live_minibuffer_is_found_by_identity_not_name() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (1 t t t t nil nil nil nil)""#]];
    let (oracle, neovm) = eval_oracle_and_neovm_expect(
        r#"(let ((old-map (current-local-map))
      (map (make-sparse-keymap))
      out)
  (unwind-protect
      (progn
        (define-key map (kbd "C-c r")
          (lambda ()
            (interactive)
            (minibuffer-with-setup-hook
                (lambda ()
                  (let ((mb (current-buffer)))
                    (rename-buffer "neovm-live-renamed")
                    (let ((look (get-buffer-create " *Minibuf-1*")))
                      (setq out (list (minibuffer-depth)
                                      (minibufferp mb t)
                                      (minibufferp "neovm-live-renamed" t)
                                      (innermost-minibuffer-p mb)
                                      (minibuffer-innermost-command-loop-p mb)
                                      (minibufferp look)
                                      (minibufferp look t)
                                      (innermost-minibuffer-p look)
                                      (minibuffer-innermost-command-loop-p look)))
                      (kill-buffer look))
                    (rename-buffer " *Minibuf-1*")))
              (read-string "P: "))))
        (use-local-map map)
        (execute-kbd-macro (vconcat (kbd "C-c r") [?\r]))
        out)
    (use-local-map old-map)))"#,
        expect,
    );
    assert_ok_eq("(1 t t t t nil nil nil nil)", &oracle, &neovm);
}
