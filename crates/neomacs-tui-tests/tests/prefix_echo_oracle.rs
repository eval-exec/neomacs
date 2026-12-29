#![cfg(unix)]
//! The echo of a key sequence and of a prefix argument: GNU shows the prompt,
//! `internal-echo-keystrokes-prefix` and the keys (`echo_update` and
//! `echo_dash`, `src/keyboard.c:552-626`).

use crate::support::*;
use std::time::Duration;

/// Type each of SEQUENCES and compare the whole display after every key: soon,
/// when only an echo that goes on may show the key, and again after the pause
/// that starts an echo (`echo-keystrokes`, one second).
fn assert_same_echo(sequences: &[&[&str]]) {
    let (mut gnu, mut neo) = boot_pair("");
    for keys in sequences {
        let mut typed = Vec::new();
        for key in *keys {
            send_both(&mut gnu, &mut neo, key);
            typed.push(*key);
            for (moment, pause) in [("soon", 400), ("later", 1000)] {
                // `read_both` returns as soon as the terminals are quiet.
                std::thread::sleep(Duration::from_millis(pause));
                read_both(&mut gnu, &mut neo, Duration::from_millis(200));
                assert_pair_exact_display(&format!("{typed:?} {moment}"), &gnu, &neo);
            }
        }
        // One at a time: a second `C-g` interrupts what the first one started,
        // such as the help on `C-g` itself after `C-h k`.
        for _ in 0..2 {
            send_both(&mut gnu, &mut neo, "C-g");
            std::thread::sleep(Duration::from_millis(400));
            read_both(&mut gnu, &mut neo, Duration::from_millis(300));
        }
    }
}

#[test]
fn prefix_arguments_are_echoed() {
    assert_same_echo(&[
        &["C-u"],
        &["C-u", "C-u"],
        &["C-u", "4", "2"],
        &["C-u", "-"],
        &["M-5", "0"],
        &["M--"],
    ]);
}

#[test]
fn keys_after_a_prefix_argument_are_echoed() {
    assert_same_echo(&[
        &["C-u", "C-x"],
        &["C-u", "4", "C-x", "r"],
        &["C-u", "C-n"],
        &["C-u", "C-h"],
        &["C-u", "f1"],
    ]);
}

#[test]
fn pending_keys_are_echoed() {
    assert_same_echo(&[
        &["C-x"],
        &["C-x", "8"],
        &["C-x", "f5"],
        &["ESC"],
        &["C-h"],
        &["M-x", "C-u"],
    ]);
}

/// The prompt of `describe-key` ends when a key arrives, because
/// `tooltip-hide` showed an empty message before the command.
#[test]
fn keys_typed_at_a_key_prompt_are_echoed() {
    assert_same_echo(&[
        &["C-h", "k"],
        &["C-h", "k", "C-x"],
        &["C-h", "k", "C-x", "8"],
        &["C-h", "k", "C-u"],
    ]);
}
