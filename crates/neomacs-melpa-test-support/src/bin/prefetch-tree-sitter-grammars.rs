//! Explicit Tree-sitter grammar preparation for `cargo xtask treesit-grammars`.
//!
//! Fetches pinned revisions, verifies each `parser.c` SHA-256 against the pin,
//! and builds the shared library through GNU Emacs's native installer. With no
//! CLI arguments, prefetches every pinned grammar (used by CI); with one or
//! more language names, prefetches only those pinned grammars.

use neomacs_melpa_test_support::{
    EXTRA_TREE_SITTER_GRAMMAR_PINS, EmacsRuntime, GNU31_TREE_SITTER_GRAMMARS,
};
use std::collections::BTreeSet;
use std::process::ExitCode;

fn main() -> ExitCode {
    #[expect(
        clippy::disallowed_methods,
        reason = "test tool: its own arguments are text"
    )]
    let requested: BTreeSet<String> = std::env::args().skip(1).collect();
    if !requested.is_empty() {
        let known: BTreeSet<&str> = GNU31_TREE_SITTER_GRAMMARS
            .iter()
            .map(|case| case.language)
            .chain(
                EXTRA_TREE_SITTER_GRAMMAR_PINS
                    .iter()
                    .map(|pin| pin.language),
            )
            .collect();
        let unknown: Vec<&str> = requested
            .iter()
            .map(String::as_str)
            .filter(|language| !known.contains(language))
            .collect();
        if !unknown.is_empty() {
            eprintln!(
                "GRAMMAR-PREFETCH: unknown pinned Tree-sitter grammar(s): {}",
                unknown.join(", ")
            );
            return ExitCode::FAILURE;
        }
    }

    let gnu = EmacsRuntime::gnu_emacs();
    let mut failures = 0;
    for case in GNU31_TREE_SITTER_GRAMMARS {
        let language = case.language;
        if !requested.is_empty() && !requested.contains(language) {
            continue;
        }
        match case.prefetch(&gnu) {
            Ok(directory) => println!(
                "verified {language} revision {} sha256={} at {}",
                case.revision,
                case.source_sha256,
                directory.display()
            ),
            Err(error) => {
                failures += 1;
                eprintln!("GRAMMAR-PREFETCH: {language} error={error}");
            }
        }
    }
    for pin in EXTRA_TREE_SITTER_GRAMMAR_PINS {
        let language = pin.language;
        if !requested.is_empty() && !requested.contains(language) {
            continue;
        }
        match pin.prefetch(&gnu) {
            Ok(directory) => println!(
                "verified {language} revision {} sha256={} at {}",
                pin.revision,
                pin.source_sha256,
                directory.display()
            ),
            Err(error) => {
                failures += 1;
                eprintln!("GRAMMAR-PREFETCH: {language} error={error}");
            }
        }
    }
    if failures == 0 {
        ExitCode::SUCCESS
    } else {
        eprintln!("{failures} grammar prefetches failed");
        ExitCode::FAILURE
    }
}
