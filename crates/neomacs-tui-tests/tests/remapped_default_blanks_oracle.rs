#![cfg(unix)]
//! Blank cells of a window whose buffer remaps the `default` face (issue
//! 1770). GNU takes every basic face from `lookup_basic_face` (src/xfaces.c),
//! which returns a realized face: its background exists on the terminal for
//! the blanks of a reused window, for margins and for the truncation mark.

use crate::support::*;
use neomacs_test_env::CompanionBinary;
use neomacs_tui_tests::{
    HangCap, MAX_POLL_SLICE, TuiLaunch, TuiSession, TuiTempDirectory, TuiTerminalConfig,
    compare_session_displays, gnu_oracle_program, neomacs_binary,
};
use std::fs::Permissions;
use std::os::unix::{fs::PermissionsExt as _, net::UnixStream};
use std::path::{Path, PathBuf};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/remapped_default_blanks.el"
);

/// The cases of the fixture, in its order.
const CASES: [&str; 6] = [
    "inverse margins on a terminal without colors",
    "inverse margins beside a remapped face",
    "inverse margins beside a remapped default",
    "margins in the color of the frame",
    "margins in a face of their own",
    "the left mark of a scrolled line",
];

fn shows(session: &TuiSession, text: &str) -> bool {
    session.text_grid().iter().any(|row| row.contains(text))
}

fn started(session: &TuiSession) -> bool {
    shows(session, "*scratch*")
}

#[test]
fn blank_cells_have_the_background_of_the_remapped_default() {
    // The standout of `screen` is italic, which a blank cell does not show.
    let terminal = TuiTerminalConfig::new("xterm-256color", 50, 160);
    let load = format!("-l {FIXTURE}");
    let mut gnu = TuiSession::gnu_emacs_on_terminal(&load, terminal.clone());
    let mut neo = TuiSession::neomacs_on_terminal(&load, terminal);
    read_answers(&mut gnu, &mut neo, |gnu, neo| started(gnu) && started(neo));
    let mut failures = Vec::new();
    for case in CASES {
        send_both_raw(&mut gnu, &mut neo, b"\x1b[15~");
        let named = |session: &TuiSession| {
            session
                .text_grid()
                .last()
                .is_some_and(|row| row.trim_end() == format!("case: {case}"))
        };
        read_answers(&mut gnu, &mut neo, |gnu, neo| {
            named(gnu) && compare_session_displays(gnu, neo).is_satisfied()
        });
        assert!(named(&gnu), "GNU must show {case:?}: {:?}", gnu.text_grid());
        let report = compare_session_displays(&gnu, &neo);
        if !report.is_satisfied() {
            failures.push(format!(
                "{case}: {} differences, first {:?}",
                report.unexpected().len(),
                report.unexpected().first(),
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_pair_exact_display("the last case", &gnu, &neo);
}

/// An editor daemon and one terminal client of it. Both are sessions, so
/// dropping this ends the client, then the daemon, then removes the socket.
struct DaemonClient {
    client: TuiSession,
    _daemon: TuiSession,
    _socket_directory: TuiTempDirectory,
}

impl DaemonClient {
    fn start(editor: &Path, client: PathBuf, name: &str) -> Self {
        // A server refuses a directory that others can read.
        let directory = TuiTempDirectory::new("nd-");
        std::fs::set_permissions(directory.path(), Permissions::from_mode(0o700))
            .expect("make the socket directory private");
        let socket = directory.path().join("s");
        let mut daemon = TuiSession::spawn_launch(
            TuiLaunch::new(editor)
                .args(["-Q", "-l", FIXTURE])
                .arg(format!("--fg-daemon={}", socket.display()))
                .env("COLORTERM", "truecolor"),
            &format!("{name}-daemon"),
        );
        let cap = HangCap::from_secs(60);
        while UnixStream::connect(&socket).is_err() {
            let slice = cap.expect_poll_slice(
                MAX_POLL_SLICE / 5,
                format_args!("{name} daemon listens: {:?}", daemon.text_grid()),
            );
            daemon.read(slice);
        }
        let client = TuiSession::spawn_launch(
            TuiLaunch::new(client)
                .arg("-s")
                .arg(&socket)
                .arg("-t")
                .env("COLORTERM", "truecolor"),
            name,
        );
        Self {
            client,
            _daemon: daemon,
            _socket_directory: directory,
        }
    }
}

/// Issue 1770: a client of a daemon draws twice after the key that reads from
/// the minibuffer. The second time the window above is reused as it is, and
/// its blank cells must keep the background of the remapped default face.
#[test]
fn a_reused_window_of_a_daemon_client_keeps_its_remapped_background() {
    let oracle = gnu_oracle_program();
    let gnu_client = oracle.with_file_name("emacsclient");
    let editor = neomacs_binary();
    let neo_client = neomacs_test_env::neomacs_companion_binary_path(
        neomacs_infra::workspace_root(),
        CompanionBinary::NeomacsClient,
    );
    let mut gnu = DaemonClient::start(&oracle, gnu_client, "GNU");
    let mut neo = DaemonClient::start(&editor, neo_client, "NEO");
    let (gnu, neo) = (&mut gnu.client, &mut neo.client);

    let shows =
        |session: &TuiSession, text: &str| session.text_grid().iter().any(|row| row.contains(text));
    let started = |session: &TuiSession| shows(session, "*scratch*");
    read_answers(gnu, neo, |gnu, neo| started(gnu) && started(neo));
    for (context, keys, echo) in [
        ("the remapped buffer", &b"\x1b[17~"[..], "case: reused"),
        ("reading from the minibuffer", &b"\x1bx"[..], "M-x"),
    ] {
        send_both_raw(gnu, neo, keys);
        read_answers(gnu, neo, |gnu, neo| {
            shows(gnu, echo) && compare_session_displays(gnu, neo).is_satisfied()
        });
        assert!(
            shows(gnu, echo),
            "{context}: GNU shows {:?}",
            gnu.text_grid()
        );
        assert_pair_exact_display(context, gnu, neo);
    }
}
