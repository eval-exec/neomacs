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
mod null_match_at_end;
mod operations;
mod operations_advanced;
mod opt_semantics;
mod posix_case_class;
mod quote_advanced;
mod quote_patterns;
mod replace_advanced;
mod replace_comprehensive;
mod replace_match_strict_edge_semantics;
mod scan_fast_paths;
mod search_spaces_regexp;
mod unibyte_trivial_regexp;
mod unicode_case_fold_paths;

#[cfg(test)]
mod suffix_literal_scan;

#[cfg(test)]
#[path = "tests/short_literal.rs"]
mod short_literal;
