#![cfg(unix)]
//! What an unhandled command error leaves in `*Messages*`: GNU puts the
//! function that signaled before the message, which the echo area does not
//! show (`print_error_message`, `src/print.c:1078-1090`).

use crate::support::*;
use std::time::Duration;

#[test]
fn command_errors_log_the_function_that_signaled() {
    let (mut gnu, mut neo) = boot_pair("");
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (defmacro log-key (key name &rest body)
               `(progn (defun ,name () (interactive) ,@body)
                       (global-set-key (kbd ,key) ',name)))
             (log-key "C-c e" log-error (error "Went wrong"))
             (log-key "C-c p" log-percent (error "%s" "100%d done"))
             (log-key "C-c u" log-user-error
                      (user-error "%s" (propertize "Not here" 'face 'bold)))
             (log-key "C-c t" log-type (car 1))
             (log-key "C-c f" log-file (signal 'file-missing '("Opening" "No such file" "/x")))
             (log-key "C-c v" log-variable (symbol-value (intern "\u2018x")))
             (log-key "C-c l" log-lambda (funcall (lambda () (car 2))))
             (log-key "C-c s" log-save
                      (write-region
                       (with-current-buffer "*Messages*"
                         (goto-char (point-max))
                         (search-backward "log starts")
                         (buffer-substring-no-properties (point) (point-max)))
                       nil "~/messages.txt" nil 'silent)
                      (message "log saved"))
             (message "log starts"))"#,
    );
    for (keys, expected) in [
        ("C-c e", "Went wrong"),
        ("C-c p", "100%d done"),
        ("C-c u", "Not here"),
        ("C-c t", "Wrong type argument: listp, 1"),
        ("C-c f", "Opening: No such file, /x"),
        ("C-c l", "Wrong type argument: listp, 2"),
        // help.el prints a hint after the message.
        (
            "C-c v",
            "Symbol\u{2019}s value as variable is void: \u{2018}x",
        ),
        ("C-c s", "log saved"),
    ] {
        send_both(&mut gnu, &mut neo, keys);
        let shown = |grid: &[String]| grid.iter().any(|row| row.trim_end() == expected);
        wait_for_both(&mut gnu, &mut neo, Duration::from_secs(10), shown);
        for (label, session) in [("GNU", &gnu), ("Neomacs", &neo)] {
            let grid = session.text_grid();
            assert!(
                shown(&grid),
                "{label}: {keys} did not show {expected:?}:\n{}",
                grid.join("\n")
            );
        }
    }
    let log = |session: &neomacs_tui_tests::TuiSession| {
        std::fs::read_to_string(session.home_dir().join("messages.txt")).expect("saved log")
    };
    let gnu_log = log(&gnu);
    assert_eq!(log(&neo), gnu_log);
    assert!(gnu_log.contains("log-error: Went wrong\n"), "{gnu_log}");
}
