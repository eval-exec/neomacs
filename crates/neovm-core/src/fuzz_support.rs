//! Typed regexp differential checks, implemented by the owning text crate.
//!
//! The `fuzzing` feature forwards the narrow comparison surface without
//! exposing regexp bytecode, engine switches, or other production internals.

pub use neovm_text::fuzz_support::{
    RegexCase, RegexCheck, RegexDifferential, RegexDivergence, RegexNotApplicable, RegexOperation,
    SearchTarget, check_regex_differential, check_regex_differential_with_backtracker_budget,
};
