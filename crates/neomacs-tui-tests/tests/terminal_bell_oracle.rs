#![cfg(unix)]
//! What makes a text terminal ring, compared with GNU Emacs by the bytes each
//! editor writes (`src/term.c` `tty_ring_bell`, `src/dispnew.c` `Fding`,
//! `src/keyboard.c` `Fcommand_error_default_function`).

use crate::support::*;
use neomacs_tui_tests::TuiSession;
use std::time::Duration;

/// How often a terminal was told to beep and to flash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bells {
    audible: usize,
    visible: usize,
}

const SILENT: Bells = Bells {
    audible: 0,
    visible: 0,
};
const BEEP: Bells = Bells {
    audible: 1,
    visible: 0,
};
const FLASH: Bells = Bells {
    audible: 0,
    visible: 1,
};

impl Bells {
    fn in_output(output: &[u8]) -> Self {
        let mut bells = SILENT;
        let mut rest = output;
        while let Some((&byte, tail)) = rest.split_first() {
            rest = tail;
            if byte == 0x07 {
                bells.audible += 1;
            } else if byte == 0x1b && tail.starts_with(b"]") {
                // BEL also ends an operating-system command.
                let end = tail
                    .iter()
                    .position(|&byte| byte == 0x07 || byte == 0x1b)
                    .map_or(tail.len(), |end| end + 1);
                rest = &tail[end..];
            } else if byte == 0x1b && tail.starts_with(b"g") {
                // `vb` of the `screen` terminals these sessions run on.
                bells.visible += 1;
            }
        }
        bells
    }
}

/// Send KEYS to both editors, wait until each shows EXPECTED, and check that
/// each rang as BELLS says. The bell precedes the message in both editors.
#[track_caller]
fn expect_bells(
    gnu: &mut TuiSession,
    neo: &mut TuiSession,
    keys: &str,
    expected: &str,
    bells: Bells,
) {
    gnu.clear_recent_output();
    neo.clear_recent_output();
    send_both(gnu, neo, keys);
    let shown = |grid: &[String]| grid.iter().any(|row| row.trim_end() == expected);
    wait_for_both(gnu, neo, Duration::from_secs(10), shown);
    for (label, session) in [("GNU", gnu), ("Neomacs", neo)] {
        let grid = session.text_grid();
        assert!(
            shown(&grid),
            "{label}: {keys} did not show {expected:?}:\n{}",
            grid.join("\n")
        );
        assert_eq!(
            Bells::in_output(session.recent_output()),
            bells,
            "{label}: {keys}"
        );
    }
}

#[test]
fn terminal_bell_rings_for_ding_errors_and_quits() {
    let (mut gnu, mut neo) = boot_pair("");
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(progn
             (defmacro bell-key (key &rest body)
               `(global-set-key (kbd ,key) (lambda () (interactive) ,@body)))
             (bell-key "C-c d" (ding) (message "did ding"))
             (bell-key "C-c v" (let ((visible-bell t)) (ding)) (message "did flash"))
             (bell-key "C-c i" (let ((ring-bell-function 'ignore)) (ding))
                       (message "did ignore"))
             (bell-key "C-c e" (error "Went wrong"))
             (bell-key "C-c m" (message "defining %S last %S"
                                        defining-kbd-macro last-kbd-macro)))"#,
    );
    expect_bells(&mut gnu, &mut neo, "C-c d", "did ding", BEEP);
    expect_bells(&mut gnu, &mut neo, "C-c v", "did flash", FLASH);
    expect_bells(&mut gnu, &mut neo, "C-c i", "did ignore", SILENT);
    expect_bells(&mut gnu, &mut neo, "C-c e", "Went wrong", BEEP);
    expect_bells(&mut gnu, &mut neo, "C-c z", "C-c z is undefined", BEEP);
    expect_bells(&mut gnu, &mut neo, "C-g", "Quit", BEEP);
    expect_bells(&mut gnu, &mut neo, "C-c m", "defining nil last nil", SILENT);
    expect_bells(&mut gnu, &mut neo, "C-x (", "Defining kbd macro...", SILENT);
    // The error ends the definition, and the macro keeps no events.
    expect_bells(&mut gnu, &mut neo, "C-c e", "Went wrong", BEEP);
    expect_bells(&mut gnu, &mut neo, "C-c m", "defining nil last []", SILENT);
}
