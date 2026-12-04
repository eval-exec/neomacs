//! Regexp oracle parity tests.

mod advanced;
mod casefold_candidate_scan;
mod comprehensive_advanced;
mod comprehensive_patterns;
mod context_semantics;
mod dfa_candidate_filter;
mod dumb_jump_corpus;
mod engine_divergence_pins;
mod gnu_divergence;
mod match_strict_edge_semantics;
mod operations;
mod operations_advanced;
mod opt_semantics;
mod quote_advanced;
mod quote_patterns;
mod replace_advanced;
mod replace_comprehensive;
mod replace_match_strict_edge_semantics;
mod unicode_case_fold_paths;

#[cfg(test)]
mod suffix_literal_scan;

#[cfg(test)]
#[path = "tests/short_literal.rs"]
mod short_literal;
