#![cfg(unix)]
//! GNU `display_line` leaves the cells of a tab that fit in the row and shows
//! the rest of it at the start of the next one.

use crate::support::*;
use neomacs_tui_tests::{TuiSession, compare_session_displays};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/wrapped_tab.el");

/// The cases of the fixture, in its order.
const CASES: [&str; 11] = [
    "beside a window",
    "whole width",
    "two tabs",
    "wide tabs",
    "line numbers",
    "a wrap prefix",
    "word wrap",
    "words before the tab",
    "point on the tab",
    "point on a tab that starts the next row",
    "point after the tab",
];

#[test]
fn a_tab_goes_on_in_the_next_screen_line() {
    let (mut gnu, mut neo) = boot_pair(&format!("-l {FIXTURE}"));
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
                "== {case}: {} differences, first {:?}\nGNU:\n{}\nNeomacs:\n{}",
                report.unexpected().len(),
                report.unexpected().first(),
                gnu.text_grid()[..26].join("\n"),
                neo.text_grid()[..26].join("\n"),
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_pair_exact_display("the last case", &gnu, &neo);

    // The two rows share the tab, and point moves over it.
    for (step, key) in [b"\x02", b"\x02", b"\x06", b"\x06", b"\x02"]
        .into_iter()
        .enumerate()
    {
        let before = gnu.screen().cursor_position();
        send_both_raw(&mut gnu, &mut neo, key);
        read_answers(&mut gnu, &mut neo, |gnu, neo| {
            gnu.screen().cursor_position() != before
                && compare_session_displays(gnu, neo).is_satisfied()
        });
        assert_ne!(
            gnu.screen().cursor_position(),
            before,
            "GNU moves, step {step}"
        );
        assert_eq!(
            neo.screen().cursor_position(),
            gnu.screen().cursor_position(),
            "motion step {step}"
        );
        assert_pair_exact_display(&format!("motion step {step}"), &gnu, &neo);
    }
}
