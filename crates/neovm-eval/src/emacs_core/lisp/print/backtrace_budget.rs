//! Shared caps for diagnostic backtraces.
//!
//! The DEBUG uncaught-signal renderer and the load-error log use one policy:
//! 20 frames, 4 arguments, 40 characters on the function name and on each
//! argument, and 4096 bytes of accumulated text. A line is recorded only when
//! the text still fits, so the last accepted line cannot push the total past
//! the budget.

pub(crate) const MAX_FRAMES: usize = 20;
pub(crate) const MAX_ARGS: usize = 4;
pub(crate) const MAX_TEXT_CHARS: usize = 40;
pub(crate) const BYTE_BUDGET: usize = 4096;
const ELLIPSIS: &str = "...";
pub(crate) const FRAME_ELLIPSIS: &str = "    ...";

pub(crate) fn cap_backtrace_text(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT_CHARS {
        return text.to_string();
    }
    let kept: String = text
        .chars()
        .take(MAX_TEXT_CHARS.saturating_sub(ELLIPSIS.len()))
        .collect();
    format!("{kept}{ELLIPSIS}")
}

/// Running byte count for a diagnostic backtrace.
///
/// Each accepted line costs `len + 1` (the line and the newline the join
/// inserts). A line that would pass 4096 is refused.
pub(crate) struct BacktraceByteBudget {
    used: usize,
}

impl BacktraceByteBudget {
    pub(crate) fn new() -> Self {
        Self { used: 0 }
    }

    pub(crate) fn try_line(&mut self, line: &str) -> bool {
        let next = self.used.saturating_add(line.len()).saturating_add(1);
        if next > BYTE_BUDGET {
            return false;
        }
        self.used = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_would_cross_the_budget_is_refused() {
        let mut budget = BacktraceByteBudget::new();
        let fitting = "x".repeat(BYTE_BUDGET - 1);
        assert!(budget.try_line(&fitting));
        assert!(!budget.try_line("y"));
        assert!(!budget.try_line(FRAME_ELLIPSIS));
    }

    #[test]
    fn cap_backtrace_text_stops_at_forty_characters() {
        let wide = "λ".repeat(80);
        let capped = cap_backtrace_text(&wide);
        assert_eq!(capped.chars().count(), MAX_TEXT_CHARS);
        assert!(capped.ends_with(ELLIPSIS));
    }
}
