//! Aligned and terminal-aware formatting for `cargo xtask perf list`.

use std::io::IsTerminal;
use std::num::NonZeroUsize;

use crate::ScenarioSpec;

const SCENARIO_LIST_GUTTER: usize = 2;
const DEFAULT_TERMINAL_COLUMNS: usize = 100;
const MIN_DESCRIPTION_COLUMNS: usize = 30;

/// Column-alignment and wrapping policy for `cargo xtask perf list`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScenarioListLayout {
    /// One aligned line per scenario (`<id padded>  <description>`), used when
    /// stdout is not a terminal so pipes and line-oriented filters (`grep`,
    /// `awk`) see every scenario on a single line.
    SingleLine,
    /// Word-wrapped descriptions with a hanging indent aligned to the
    /// description column, bounded to `columns` display columns (keeping at
    /// least `MIN_DESCRIPTION_COLUMNS` for the description column).
    Wrapped { columns: NonZeroUsize },
}

pub(crate) fn detect_scenario_list_layout() -> ScenarioListLayout {
    if !std::io::stdout().is_terminal() {
        return ScenarioListLayout::SingleLine;
    }
    let columns = query_terminal_columns()
        .or_else(parse_columns_env)
        .unwrap_or(const { NonZeroUsize::new(DEFAULT_TERMINAL_COLUMNS).unwrap() });
    ScenarioListLayout::Wrapped { columns }
}

#[cfg(unix)]
fn query_terminal_columns() -> Option<NonZeroUsize> {
    rustix::termios::tcgetwinsize(std::io::stdout())
        .ok()
        .and_then(|winsize| NonZeroUsize::new(usize::from(winsize.ws_col)))
}

#[cfg(not(unix))]
fn query_terminal_columns() -> Option<NonZeroUsize> {
    None
}

fn parse_columns_env() -> Option<NonZeroUsize> {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .and_then(NonZeroUsize::new)
}

fn wrap_description_words(description: &str, max_width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for word in description.split_whitespace() {
        let word_len = word.chars().count();
        if current.is_empty() {
            current.push_str(word);
            current_len = word_len;
        } else if current_len + 1 + word_len <= max_width {
            current.push(' ');
            current.push_str(word);
            current_len += 1 + word_len;
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
            current_len = word_len;
        }
    }

    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

pub(crate) fn format_scenario_list_lines(
    specs: &[ScenarioSpec],
    layout: ScenarioListLayout,
) -> Vec<String> {
    let id_width = specs
        .iter()
        .map(|spec| spec.id.as_str().chars().count())
        .max()
        .unwrap_or(0);
    let indent = id_width + SCENARIO_LIST_GUTTER;
    let gutter = " ".repeat(SCENARIO_LIST_GUTTER);
    let mut out = Vec::with_capacity(specs.len());

    for spec in specs {
        let id = spec.id.as_str();
        let description = spec.description.trim();
        if description.is_empty() {
            out.push(id.to_string());
            continue;
        }
        match layout {
            ScenarioListLayout::SingleLine => {
                out.push(format!("{id:<id_width$}{gutter}{description}"));
            }
            ScenarioListLayout::Wrapped { columns } => {
                let desc_width = columns
                    .get()
                    .saturating_sub(indent)
                    .max(MIN_DESCRIPTION_COLUMNS);
                let wrapped = wrap_description_words(description, desc_width);
                if let Some((first, rest)) = wrapped.split_first() {
                    out.push(format!("{id:<id_width$}{gutter}{first}"));
                    for continuation in rest {
                        out.push(format!("{:indent$}{continuation}", ""));
                    }
                } else {
                    out.push(id.to_string());
                }
            }
        }
    }

    out
}
