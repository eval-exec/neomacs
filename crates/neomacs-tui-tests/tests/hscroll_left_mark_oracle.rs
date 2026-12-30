#![cfg(unix)]
//! Lines of a window that is scrolled sideways. GNU `display_line`
//! (src/xdisp.c) puts the left truncation mark on every line that is not
//! empty, also on one that ends left of the window.

use crate::support::*;
use neomacs_tui_tests::{TuiSession, compare_session_displays};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/hscroll_left_mark.el");

/// The cases of the fixture, in its order.
const CASES: [&str; 22] = [
    "lines",
    "short last line",
    "last line of just that width",
    "no last line",
    "one line",
    "empty buffer",
    "right to left",
    "right to left, short last line",
    "line numbers",
    "line numbers, short last line",
    "line numbers, last line of just that width",
    "replaced text",
    "overlay strings",
    "a face to the edge",
    "a prefix",
    "one column",
    "very long lines",
    "very long lines with a prefix and numbers",
    "strings after the text",
    "strings of several lines",
    "point on a hidden line",
    "point on the hidden last line",
];

#[test]
fn lines_scrolled_out_sideways_keep_the_left_mark() {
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
            let rows = |session: &TuiSession| session.text_grid()[..14].join("\n");
            failures.push(format!(
                "== {case}: {} differences, first {:?}\nGNU:\n{}\nNeomacs:\n{}",
                report.unexpected().len(),
                report.unexpected().first(),
                rows(&gnu),
                rows(&neo),
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_pair_exact_display("the last case", &gnu, &neo);
}
