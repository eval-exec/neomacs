//! Outcomes of a stimulus wait.
//!
//! A hang cap is a backstop. Reaching it is not a successful observation, so
//! the wait returns this `#[must_use]` value and the tui-tests crate denies
//! `unused_must_use`. Dropping the outcome (or silencing it with `let _`) is
//! how an unfinished screen used to reach an assertion.
//!
//! [`WaitOutcome`] is the pair: both editors, or neither. A one-session wait
//! cannot fill `Expired { gnu, neo }` without inventing the other editor, so
//! it returns [`ScreenWait`] instead. Both types share [`require`](WaitOutcome::require)
//! / [`ScreenWait::require`] as the panic that prints the grids it actually
//! observed. [`crate::pair::require_both`] is the pair entry point.

/// Both editors reached the predicate, or the hang cap ended first.
///
/// `Matched` is the only outcome an assertion may treat as success.
/// `Expired` carries the grids so the panic can show them; it is not a grid
/// to compare.
#[must_use = "match WaitOutcome::Matched or WaitOutcome::Expired, or call require_both; an ignored expiry compares an unfinished screen"]
#[derive(Debug)]
pub enum WaitOutcome {
    Matched { gnu: Vec<String>, neo: Vec<String> },
    Expired { gnu: Vec<String>, neo: Vec<String> },
}

impl WaitOutcome {
    /// Panic when the hang cap won. A matched wait returns nothing: the
    /// screens stay on the sessions, and this function does not hand the
    /// grids back for a comparison that skipped the predicate.
    #[track_caller]
    pub fn require(self) {
        let Self::Expired { gnu, neo } = self else {
            return;
        };
        panic!(
            "hang cap expired before both screens matched\nGNU:\n{}\nNeomacs:\n{}",
            join_grid(&gnu),
            join_grid(&neo),
        );
    }
}

/// One editor reached the predicate, or the hang cap ended first.
///
/// This is the one-session counterpart of [`WaitOutcome`]. It is a separate
/// type so a single PTY cannot be stored as a GNU/Neomacs pair.
#[must_use = "match ScreenWait::Matched or ScreenWait::Expired, or call ScreenWait::require; an ignored expiry compares an unfinished screen"]
#[derive(Debug)]
pub enum ScreenWait {
    Matched(Vec<String>),
    Expired(Vec<String>),
}

impl ScreenWait {
    /// Panic when the hang cap won. On a match, the grid is returned only so
    /// a caller can keep reading the screen it just proved; discarding it
    /// with `;` is fine. An expired wait does not return a grid.
    #[track_caller]
    pub fn require(self) -> Vec<String> {
        match self {
            Self::Matched(grid) => grid,
            Self::Expired(grid) => panic!(
                "hang cap expired before the screen matched\n{}",
                join_grid(&grid),
            ),
        }
    }
}

fn join_grid(grid: &[String]) -> String {
    let mut out = String::new();
    for (index, row) in grid.iter().enumerate() {
        out.push_str(&format!("{index:02} {row}\n"));
    }
    out
}
