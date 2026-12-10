//! Compile-fail contracts for the B9 load witness (lead #22394, Part 2).
//!
//! A load body takes a `LoadTurn`; `with_load_turn` is its only mint and runs
//! under the World turn. The fixtures hold that a turn cannot be forged, kept
//! past the call that minted it, or sent to another thread, and that the load
//! body does not run without one. The pass fixtures are the compiling
//! controls: the same calls with a turn from `with_load_turn` compile.

#[test]
#[cfg(feature = "contract-fixtures")]
fn load_turn_compile_contracts() {
    super::trybuild_lock::with_cases(|cases| {
        cases.pass("tests/load_turn_pass/*.rs");
        cases.compile_fail("tests/load_turn_ui/*.rs");
    });
}
