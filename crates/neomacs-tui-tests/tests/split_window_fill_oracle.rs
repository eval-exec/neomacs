#![cfg(unix)]
//! What fills a line up to the `|` between two windows keeps its face. On a
//! GNU terminal every cell is a glyph, and the border replaces only the last.

use crate::support::*;
use neomacs_tui_tests::{TuiSession, compare_session_displays};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/split_window_fill.el");

/// The cases of the fixture, in its order.
const CASES: [&str; 10] = [
    "short mode line",
    "empty mode line",
    "mode line that comes out empty",
    "empty header line and tab line",
    "mode line of just that width",
    "space in the mode line",
    "short header line and tab line",
    "tab over the border, truncated",
    "space over the border",
    "face to the edge",
];

#[test]
fn lines_keep_their_face_up_to_the_window_border() {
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
                "== {case}: {} differences, first {:?}",
                report.unexpected().len(),
                report.unexpected().first(),
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_pair_exact_display("the last case", &gnu, &neo);
}
