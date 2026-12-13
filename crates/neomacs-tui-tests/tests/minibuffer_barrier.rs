//! `eval_expression` must return only after the eval minibuffer exits.
//!
//! A form longer than the minibuffer scrolls its `Eval:` prompt row out of
//! view while the minibuffer is still open, so "the prompt text is gone" is
//! not by itself a usable exit signal.  The pair harness also requires the
//! menu bar's `Minibuf` item to drop and the form's tail to leave the last
//! row; this test keeps a form under the cursor long enough to scroll the
//! prompt away and then asserts the barrier held.

use crate::support::*;
use neomacs_tui_tests::{
    RawTerminalSnapshot, TuiSession, assert_raw_terminal_snapshots_eq, color_diffs_in,
    format_color_diffs,
};
use std::time::Duration;

fn assert_menu_bar_row_matches_gnu_cells(label: &str, gnu: &TuiSession, neo: &TuiSession) {
    let find_row = |session: &TuiSession| -> u16 {
        session
            .text_grid()
            .iter()
            .position(|row| row.contains("File Edit Options Buffers"))
            .unwrap_or_else(|| panic!("{label}: {} has no menu-bar row", session.name))
            as u16
    };
    let gnu_row = find_row(gnu);
    let neo_row = find_row(neo);
    assert_eq!(
        neo_row, gnu_row,
        "{label}: menu-bar row index differs from GNU"
    );
    let (_, cols) = gnu.screen_size();
    let diffs = color_diffs_in(gnu.screen(), neo.screen(), gnu_row..gnu_row + 1, 0..cols);
    assert!(
        diffs.is_empty(),
        "{label}: menu-bar row {gnu_row} colors diverged from GNU:\n{}",
        format_color_diffs(&diffs, 16)
    );
    let gnu_snap = RawTerminalSnapshot::capture_rows(gnu.screen(), gnu_row..gnu_row + 1);
    let neo_snap = RawTerminalSnapshot::capture_rows(neo.screen(), neo_row..neo_row + 1);
    assert_raw_terminal_snapshots_eq(label, &gnu_snap, &neo_snap);
}

#[test]
fn eval_expression_waits_out_a_scrolled_minibuffer() {
    let (mut gnu, mut neo) = boot_pair("");
    let mut form = String::from("(progn\n");
    for index in 0..60 {
        form.push_str(&format!("  ;; filler line {index}\n"));
    }
    form.push_str("  (insert \"SCROLLED-MINIBUFFER-EXITED\")\n  (goto-char (point-min)))\n");
    eval_expression(&mut gnu, &mut neo, &form);
    for (label, session) in [("GNU", &gnu), ("Neomacs", &neo)] {
        let grid = session.text_grid();
        assert!(
            grid.iter()
                .any(|row| row.contains("SCROLLED-MINIBUFFER-EXITED")),
            "{label} returned from eval_expression before the form ran:\n{}",
            grid.join("\n")
        );
        assert!(
            !grid
                .iter()
                .any(|row| row.contains("File Edit Options Buffers") && row.contains("Minibuf")),
            "{label} returned from eval_expression while the minibuffer was still open:\n{}",
            grid.join("\n")
        );
    }
}

/// The barrier's menu-bar observable is GNU's, not an invention: the item
/// `minibuffer-local-map` adds is visible in both editors exactly while a
/// minibuffer is active.
#[test]
fn the_tty_menu_bar_shows_minibuf_only_while_a_minibuffer_is_active() {
    let (mut gnu, mut neo) = boot_pair("");
    let menu_row = |grid: &[String]| {
        grid.iter()
            .find(|row| row.contains("File Edit Options Buffers"))
            .cloned()
            .unwrap_or_default()
    };
    let shows_minibuf = |grid: &[String]| menu_row(grid).contains("Minibuf");
    let minibuf_gone = |grid: &[String]| {
        !grid
            .iter()
            .any(|row| row.contains("File Edit Options Buffers") && row.contains("Minibuf"))
    };
    for (label, session) in [("GNU", &gnu), ("Neomacs", &neo)] {
        assert!(
            !shows_minibuf(&session.text_grid()),
            "{label} shows the Minibuf menu item at rest"
        );
    }
    assert_menu_bar_row_matches_gnu_cells("tty menu bar at rest", &gnu, &neo);
    send_both(&mut gnu, &mut neo, "M-:");
    let prompt_ready = |grid: &[String]| grid.last().is_some_and(|row| row.contains("Eval:"));
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(8), prompt_ready).require();
    read_both(&mut gnu, &mut neo, Duration::from_millis(300));
    for (label, session) in [("GNU", &gnu), ("Neomacs", &neo)] {
        assert!(
            shows_minibuf(&session.text_grid()),
            "{label} does not show the Minibuf menu item inside M-:"
        );
    }
    assert_menu_bar_row_matches_gnu_cells("tty menu bar with active minibuffer", &gnu, &neo);
    send_both(&mut gnu, &mut neo, "C-g");
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(8), minibuf_gone).require();
    read_both(&mut gnu, &mut neo, Duration::from_millis(300));
    for (label, session) in [("GNU", &gnu), ("Neomacs", &neo)] {
        assert!(
            minibuf_gone(&session.text_grid()),
            "{label} kept the Minibuf menu item after C-g"
        );
    }
    assert_menu_bar_row_matches_gnu_cells("tty menu bar after C-g", &gnu, &neo);
}
