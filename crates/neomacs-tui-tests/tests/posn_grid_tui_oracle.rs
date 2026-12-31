#![cfg(unix)]
//! Positions all over a terminal window, against GNU 31.1.
//!
//! GNU answers `posn-at-x-y` and a mouse event with one function
//! (`make_lispy_position`, src/keyboard.c) on every kind of frame. The
//! graphical counterpart is `posn_grid_gui_oracle` in `neomacs-gui-tests`.

use neomacs_tui_tests::{
    TuiLaunch, TuiProcessOutcome, TuiSession, TuiTempDirectory, TuiTerminalConfig,
};
use std::path::PathBuf;
use std::time::Duration;

const GRID: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/posn-grid-tui.el");
const SCROLLED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/posn-scrolled-tui.el");
const ROWS: u16 = 40;
const COLUMNS: u16 = 120;

/// Zero-based cells: both ends of a right-to-left row, the space and the word
/// in it, and the inside and the end of a tab in the row below.
const CLICKS: [(u16, u16); 6] = [
    (0, 0),
    (COLUMNS - 1, 0),
    (COLUMNS - 5, 0),
    (COLUMNS - 7, 0),
    (COLUMNS - 5, 1),
    (3, 1),
];

#[derive(Clone, Copy, Debug)]
enum Question {
    EveryCell,
    Clicks,
    /// Positions, cells and goal columns in lines scrolled sideways.
    ScrolledLines,
}

impl Question {
    fn probe(self) -> &'static str {
        match self {
            Self::EveryCell | Self::Clicks => GRID,
            Self::ScrolledLines => SCROLLED,
        }
    }
}

fn observe(program: PathBuf, editor: &str, question: Question) -> Vec<String> {
    let home = TuiTempDirectory::new("neomacs-posn-grid-tui-");
    let out = home.path().join("posn-grid.out");
    let ready = home.path().join("posn-grid.ready");
    let mut launch = TuiLaunch::new(program.as_os_str())
        .arg("-nw")
        .arg("-Q")
        .arg("-l")
        .arg(question.probe())
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("POSN_GRID_OUT", &out);
    if matches!(question, Question::Clicks) {
        launch = launch.env("POSN_GRID_READY", &ready);
    }
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        editor,
        TuiTerminalConfig::new("xterm-256color", ROWS, COLUMNS),
    );
    if matches!(question, Question::Clicks) {
        session.read_until(Duration::from_secs(60), |_| ready.exists());
        for (x, y) in CLICKS {
            let (x, y) = (x + 1, y + 1);
            session.send(format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").as_bytes());
            session.read(Duration::from_millis(50));
        }
    }
    assert_eq!(
        session.run_to_completion(Duration::from_secs(90)),
        TuiProcessOutcome::Exited,
        "{editor} {question:?}; grid:\n{}",
        session.text_grid().join("\n")
    );
    let records = std::fs::read_to_string(&out).expect("the probe's records");
    let mut lines: Vec<String> = records.lines().map(str::to_owned).collect();
    assert_eq!(lines.pop().as_deref(), Some("POSN-GRID-DONE"), "{editor}");
    lines
}

fn compare(question: Question) {
    let gnu = observe(
        neomacs_tui_tests::oracle::gnu_oracle_program(),
        "GNU",
        question,
    );
    let neo = observe(neomacs_tui_tests::neomacs_binary(), "Neomacs", question);
    assert_eq!(gnu.len(), neo.len());
    let diverging: Vec<String> = gnu
        .iter()
        .zip(&neo)
        .filter(|(gnu, neo)| gnu != neo)
        .map(|(gnu, neo)| format!("  gnu {gnu}\n  neo {neo}"))
        .collect();
    assert!(
        diverging.is_empty(),
        "{} of {} positions differ from GNU 31.1:\n{}",
        diverging.len(),
        gnu.len(),
        diverging.join("\n")
    );
}

#[test]
fn tty_positions_match_gnu_all_over_a_window() {
    compare(Question::EveryCell);
}

/// GNU numbers a scrolled line after the first visible cell of its text
/// (`move_it_in_display_line_to`, src/xdisp.c).
#[test]
fn tty_positions_in_lines_scrolled_sideways_match_gnu() {
    compare(Question::ScrolledLines);
}

#[test]
fn tty_clicks_in_reversed_rows_and_tabs_match_gnu() {
    compare(Question::Clicks);
}
