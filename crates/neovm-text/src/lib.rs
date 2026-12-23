//! Text processing layer shared with `neovm-core`.
//!
//! Extracted from `neovm-core`; the core crate keeps its stable module
//! paths as re-exports.

pub mod code_conversion_workspace;
pub mod emacs_core;
pub mod encoding;

/// Typed regexp cases and differential outcomes for fuzz targets and tests.
/// Engine internals and routing controls remain private to this crate.
#[cfg(any(test, feature = "fuzzing", feature = "test-support"))]
#[doc(hidden)]
pub mod fuzz_support;

/// Engine entry points for `benches/regex_engine.rs`.
#[cfg(feature = "regex-bench")]
#[doc(hidden)]
pub mod regex_bench;

/// Test-only authority fence for core-owned tests of moved text fixtures:
/// the signed test_support::authority delegates for the regex/DFA/parse-cache
/// TLS resets and the regex perf probes.
#[cfg(feature = "test-support")]
pub mod test_support;

#[cfg(any(test, feature = "test-support"))]
pub mod test_utils;
