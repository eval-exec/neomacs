#![cfg(unix)]
//! GNU `display_line` leaves the cells of a tab that fit in the row and shows
//! the rest of it at the start of the next one.

use crate::support::*;
use neomacs_tui_tests::{TuiSession, compare_session_displays};

const TABS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/wrapped_tab.el");
const SPACES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/wrapped_space.el");

/// The cases of the fixture, in its order.
const TAB_CASES: [&str; 11] = [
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

const SPACE_CASES: [&str; 16] = [
    "a width",
    "whole width",
    "a relative width",
    "a column",
    "a column from the second row",
    "wider than a row",
    "two spaces",
    "no text after it",
    "line numbers",
    "a wrap prefix",
    "word wrap",
    "in an overlay string",
    "in a display string",
    "point on the space",
    "point on a space without room",
    "point after the space",
];

#[test]
fn a_tab_goes_on_in_the_next_screen_line() {
    let (mut gnu, mut neo) = compare_cases(TABS, &TAB_CASES);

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

/// GNU `produce_stretch_glyph` cuts such a space at the edge and does not show
/// the rest of it.
#[test]
fn a_display_space_ends_at_the_edge_of_a_continued_line() {
    compare_cases(SPACES, &SPACE_CASES);
}

/// Show each case of FIXTURE in both editors and compare every cell.
fn compare_cases(fixture: &str, cases: &[&str]) -> (TuiSession, TuiSession) {
    let (mut gnu, mut neo) = boot_pair(&format!("-l {fixture}"));
    let mut failures = Vec::new();
    for case in cases {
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
    (gnu, neo)
}
