//! Compiler contracts for sealed cons-cell writes, one-shot `store_cons_slot`,
//! and crate-private `ConsWritePermit` typestate (AM2 §8 / AM2-P10).

#[cfg(feature = "contract-fixtures")]
#[path = "thread_safety_ui/support/fixture_target.rs"]
mod fixture_target;

#[cfg(feature = "contract-fixtures")]
#[path = "thread_safety_ui/support/trybuild_lock.rs"]
mod trybuild_lock;

// Compile the positive downstream client directly inside this integration crate
// (matching `p1rv_contracts.rs` so trybuild stays a fast metadata check).
#[cfg(feature = "contract-fixtures")]
#[path = "cons_write_permit_pass/high_level_setters_and_one_shot.rs"]
mod high_level_setters_and_one_shot;

#[test]
#[cfg(feature = "contract-fixtures")]
fn cons_write_permit_positive_api_compiles() {
    high_level_setters_and_one_shot::check_api_surface();
}

#[test]
#[cfg(feature = "contract-fixtures")]
fn cons_write_permit_compile_contracts() {
    trybuild_lock::with_cases(|cases| {
        for fixture in fixture_target::FixtureTarget::current().fixtures(
            "tests/cons_write_permit_ui",
            "tests/cons_write_permit_ui/arm64_macos",
        ) {
            cases.compile_fail(fixture);
        }
    });
}
